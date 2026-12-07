//! orbitctl — command-line client for orbitd.
//!
//! Deliberately thin: it only speaks D-Bus to the daemon, exactly as the Shell
//! extension does. If something works here and not in the extension, the bug is
//! in the extension, not the daemon.

// The key-file format and the §3 trust checks, shared with the daemon and with the PAM helper
// rather than reimplemented here. A staging file `orbitctl` writes and the helper refuses to parse
// is a bug that only shows up at a lock screen, so there is exactly one implementation of the
// format and one of the checks.
#[allow(dead_code)]
#[path = "../auth/mod.rs"]
mod auth;

const DEST: &str = "dev.orbit.Daemon";
const PATH: &str = "/dev/orbit/Daemon";
const IFACE: &str = "dev.orbit.Daemon1";

/// Print a voice result. Shared by `listen` and `say` so both report identically — the point of
/// `say` is to be the same path as speech minus the microphone.
fn print_voice(json: &str) -> Result<(), Box<dyn std::error::Error>> {
    let v: serde_json::Value = serde_json::from_str(json)?;
    let heard = v["heard"].as_str().unwrap_or("");
    if !heard.is_empty() {
        println!("heard   : {heard:?}");
    }
    if let Some(ms) = v["transcribe_ms"].as_u64() {
        if ms > 0 {
            println!("took    : {ms} ms to transcribe");
        }
    }
    match v["intent"].as_str() {
        Some(i) => println!("matched : {i}"),
        None => println!("matched : nothing"),
    }
    println!(
        "{}: {}",
        if v["acted"].as_bool().unwrap_or(false) { "did" } else { "did NOT act" },
        v["outcome"].as_str().unwrap_or("")
    );
    Ok(())
}

/// Play a WAV file through the desktop's audio, blocking until it finishes.
///
/// `pw-play` first for the reason `stream/pipeline.rs` gives at length: it talks to PipeWire directly,
/// where `paplay` reaches the same server through the `pipewire-pulse` shim. The fallback exists
/// because the shim is what is present on a machine that has not moved off PulseAudio yet.
///
/// A failure to play is reported and not fatal. The levels above are the measurement; hearing it is
/// the confirmation, and a machine with no working output should still get the numbers.
async fn play(path: &str) {
    for prog in ["pw-play", "paplay"] {
        match tokio::process::Command::new(prog).arg(path).status().await {
            Ok(st) if st.success() => return,
            // Spawned and failed is a real error worth reporting; not found is just the next
            // candidate's turn.
            Ok(st) => {
                eprintln!("  ({prog} exited {}) ", st.code().unwrap_or(-1));
                return;
            }
            Err(_) => continue,
        }
    }
    eprintln!("  (neither pw-play nor paplay is installed, so nothing was played)");
}

/// Die quietly when our output is closed, the way every other Unix tool does.
///
/// Rust disables SIGPIPE at startup so that writes return EPIPE instead of killing the process —
/// sensible for a server, wrong for a command-line tool. The consequence is that `orbitctl plugins
/// | head -3` ends in a Rust panic and a backtrace hint, which looks like a crash in the middle of
/// a perfectly ordinary pipeline.
///
/// Restoring the default handler makes the kernel terminate us on EPIPE, silently.
/// One line of the live hunt readout.
///
/// Shows the raw sample next to the smoothed one on purpose: the gap between the two *is* the noise
/// the filter is removing, and hiding it would make the smoothed figure look more precise than it is.
/// There is no distance anywhere in here, and there must not be — see `plugin::hunt`.
fn render_hunt(r: &serde_json::Value) -> String {
    let state = r["state"].as_str().unwrap_or("?");
    let head = r["headline"].as_str().unwrap_or("");
    // A phone that refuses to advertise never produces a sample, so without this the readout would sit
    // on "listening…" for ever with the actual reason (usually an ungranted Android permission)
    // visible only in the daemon log.
    if let Some(err) = r["phone_error"].as_str() {
        if r["samples"].as_u64().unwrap_or(0) == 0 {
            return format!("the phone will not advertise: {err}");
        }
    }
    if state == "searching" || state == "lost" {
        return head.to_string();
    }
    let sm = r["smoothed_dbm"].as_f64().unwrap_or_default();
    let bars = r["bars"].as_u64().unwrap_or(0) as usize;
    let sig = r["signal"].as_str().unwrap_or("");
    let bar: String = "#".repeat(bars) + &".".repeat(5usize.saturating_sub(bars));
    let mut out = format!("{head:<40} [{bar}] {sm:>6.1} dBm {sig:<12}");
    if let Some(d) = r["delta_db"].as_f64() {
        out.push_str(&format!(" d{d:+5.1} dB/4s"));
    }
    if let Some(raw) = r["raw_dbm"].as_i64() {
        out.push_str(&format!("  (raw {raw})"));
    }
    out
}

/// Where `unlock enroll` puts the key for the user to install.
///
/// Under `$XDG_DATA_HOME` rather than `/etc`, deliberately and pointedly: this process runs as the
/// user, so anything it can write is somewhere malware running as the user can write, and a key
/// read from there would be worth nothing. The file is a **draft**; `sudo install` is what makes it
/// an enrolment. See docs/UNLOCK_DESIGN.md §3.
fn staging_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local/share")
        });
    base.join("orbit/unlock.pub.staged")
}

fn die_quietly_on_closed_output() {
    // SAFETY: setting a signal disposition to SIG_DFL before any threads exist is well defined, and
    // this runs first in main.
    unsafe {
        extern "C" {
            fn signal(sig: i32, handler: usize) -> usize;
        }
        const SIGPIPE: i32 = 13;
        const SIG_DFL: usize = 0;
        signal(SIGPIPE, SIG_DFL);
    }
}

/// Prompt for a secret without echoing it.
///
/// Passphrases are never taken from argv. A command line is visible in the shell history and in `ps` to
/// every process on the machine, which would make the store's slow hash pointless.
fn ask_hidden(prompt: &str) -> anyhow::Result<String> {
    use std::io::{BufRead, Write};
    let mut out = std::io::stdout();
    write!(out, "{prompt}")?;
    out.flush()?;

    // `stty -echo` rather than a crate: this is one syscall's worth of behaviour and the binary already
    // shells out for far more than this.
    let echo_off = std::process::Command::new("stty")
        .arg("-echo")
        .stdin(std::process::Stdio::inherit())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);

    if echo_off {
        // Restored even when the read failed, or the terminal is left silently swallowing input.
        let _ = std::process::Command::new("stty")
            .arg("echo")
            .stdin(std::process::Stdio::inherit())
            .status();
        println!();
    }
    read?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

/// The human-readable half of a D-Bus error, without the type noise around it.
fn dbus_reason(e: &zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(_, Some(reason), _) => reason.clone(),
        other => other.to_string(),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    die_quietly_on_closed_output();
    let cmd = std::env::args().nth(1).unwrap_or_else(|| "status".into());

    let conn = match zbus::Connection::session().await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cannot reach the session bus: {e}");
            std::process::exit(1);
        }
    };
    let proxy = match zbus::Proxy::new(&conn, DEST, PATH, IFACE).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("cannot reach orbitd: {e}\nis it running?  systemctl --user status orbit-daemon");
            std::process::exit(1);
        }
    };

    match cmd.as_str() {
        "ping" => {
            let r: String = proxy.call("Ping", &()).await?;
            println!("{r}");
        }
        "capabilities" | "caps" => {
            let json: String = proxy.call("Capabilities", &()).await?;
            // Pretty-print so this is readable without piping through jq.
            match serde_json::from_str::<serde_json::Value>(&json) {
                Ok(v) => println!("{}", serde_json::to_string_pretty(&v)?),
                Err(_) => println!("{json}"),
            }
        }
        "limitations" | "limits" => {
            let v: Vec<String> = proxy.call("Limitations", &()).await?;
            if v.is_empty() {
                println!("no limitations — everything probed as available");
            } else {
                for l in v {
                    println!("  - {l}");
                }
            }
        }
        "status" => {
            let ver: String = proxy.get_property("Version").await.unwrap_or_default();
            let json: String = proxy.call("Capabilities", &()).await?;
            let v: serde_json::Value = serde_json::from_str(&json)?;
            println!("orbitd {ver}  on {}", v["hostname"].as_str().unwrap_or("?"));
            println!("  kernel      {}", v["kernel"].as_str().unwrap_or("?"));
            println!("  session     {}", v["session_type"].as_str().unwrap_or("?"));
            println!("  lockdown    {:?}", v["lockdown"]);
            println!("  monitors    {}", v["compositor"]["monitors"]);
            println!("  screencast  v{}", v["compositor"]["screencast_version"]);
            println!(
                "  input       keyboard/pointer/touch mask = {}",
                v["compositor"]["remote_desktop_device_types"]
            );
            println!(
                "  h264        decode={} encode={} lowpower={}",
                v["codecs"]["h264_decode"], v["codecs"]["h264_encode"],
                v["codecs"]["h264_encode_lowpower"]
            );
            println!("  webcam      {}", v["virtual_camera"]["device"]);
            println!(
                "  lights      hyperhdr={}  wled-direct={}",
                v["ambient"]["hyperhdr_reachable"], v["ambient"]["wled_reachable"]
            );
            let limits: Vec<String> = proxy.call("Limitations", &()).await?;
            if limits.is_empty() {
                println!("\nno limitations");
            } else {
                println!("\nlimitations ({}):", limits.len());
                for l in limits {
                    println!("  - {l}");
                }
            }
        }
        // Named `paths`, not `links`: the URL-sharing feature owns `link`/`links`, and having both answer
        // to the same word meant this arm silently shadowed it.
        "paths" | "probe" => {
            let json: String = proxy.call("ProbeLinks", &()).await?;
            let v: serde_json::Value = serde_json::from_str(&json)?;
            let arr = v.as_array().cloned().unwrap_or_default();
            if arr.is_empty() {
                println!("no routed transport paths found");
            }
            for q in arr {
                let fmt = |v: &serde_json::Value| match v.as_f64() {
                    Some(x) => format!("{x:>8.2}ms"),
                    None => format!("{:>10}", "—"),
                };
                println!(
                    "{:<16} {:<14} peer {:<16} rtt {}  jitter {}  loss {:>5.1}%",
                    q["kind"].as_str().unwrap_or("?"),
                    q["interface"].as_str().unwrap_or("?"),
                    q["peer"].as_str().unwrap_or("?"),
                    fmt(&q["rtt_ms"]),
                    fmt(&q["jitter_ms"]),
                    q["loss_pct"].as_f64().unwrap_or(0.0),
                );
            }
        }
        "features" | "verdicts" => {
            let v: Vec<(String, String, String)> = proxy.call("LinkVerdicts", &()).await?;
            for (name, state, detail) in v {
                let mark = match state.as_str() {
                    "ok" => "OK  ",
                    "insufficient" => "NO  ",
                    _ => "??  ",
                };
                println!("{mark}{name:<22} {detail}");
            }
        }
        "plugins" => {
            let v: Vec<(String, String, String, String)> = proxy.call("Plugins", &()).await?;
            for (id, name, state, reason) in v {
                let mark = match state.as_str() {
                    "ready" | "active" => "OK  ",
                    "unavailable" => "NO  ",
                    _ => "--  ",
                };
                println!("{mark}{id:<18} {name:<20} {state}");
                if !reason.is_empty() {
                    println!("    reason: {reason}");
                }
            }
        }
        "cost" | "matrix" => {
            let json: String = proxy.call("CostReport", &()).await?;
            let v: serde_json::Value = serde_json::from_str(&json)?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        "snapshot" => {
            let json: String = proxy.call("PluginSnapshot", &()).await?;
            let v: serde_json::Value = serde_json::from_str(&json)?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        "announce" => {
            let r: String = proxy.call("Announce", &()).await?;
            println!("{r}");
        }
        "peers" => {
            let v: Vec<(String, String, String, String)> = proxy.call("Peers", &()).await?;
            if v.is_empty() {
                println!("no peers seen yet — try `orbitctl announce`");
            }
            for (id, name, kind, fp) in v {
                println!("{name}  ({kind})");
                println!("  id          {id}");
                println!("  fingerprint {fp}");
            }
        }
        "sessions" => {
            // Distinct from `peers`: a phone can be known and paired but not reachable.
            let v: Vec<(String, String)> = proxy.call("Sessions", &()).await?;
            if v.is_empty() {
                println!("no live sessions.");
                println!("`orbitctl peers` shows devices that are known but not connected.");
            }
            for (id, name) in v {
                println!("{name}  {id}");
            }
        }
        "selftest" => {
            let ver: String = proxy.call("ProtocolSelfTest", &()).await?;
            println!("{ver}");
        }
        "identity" => {
            let fp: String = proxy.get_property("TlsFingerprint").await?;
            let id: String = proxy.get_property("DeviceId").await?;
            println!("device id   {id}");
            println!("fingerprint {fp}");
            println!("\nCompare the fingerprint on both devices before confirming a pairing.");
        }
        // ── Phase 3 surfaces ────────────────────────────────────────────────
        "phonecost" => {
            let json: String = proxy.call("PhoneCost", &()).await?;
            let v: serde_json::Value = serde_json::from_str(&json)?;
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        "cost-request" => {
            let n: u32 = proxy.call("RequestPhoneCost", &()).await?;
            println!("asked {n} device(s) for a cost report; re-run `orbitctl cost` in a moment");
        }
        "notifications" | "notifs" => {
            let json: String = proxy.call("Notifications", &()).await?;
            let v: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap_or_default();
            if v.is_empty() {
                println!("nothing in the shade.");
                println!("If the phone is connected, the listener grant is the usual cause:");
                println!("  Settings -> Notifications -> Special access -> Notification access -> Orbit");
                println!("  (Android 13: App info -> ... -> Allow restricted settings first)");
            }
            for n in &v {
                let s = |k: &str| n[k].as_str().unwrap_or("").to_string();
                println!(
                    "[{:>4}] {:<18} {}",
                    n["rank"].as_i64().unwrap_or(0),
                    s("class"),
                    s("app_name")
                );
                if !s("title").is_empty() {
                    println!("        {}", s("title"));
                }
                if !s("text").is_empty() {
                    println!("        {}", s("text"));
                }
                let acts: Vec<String> = n["actions"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                format!(
                                    "{}:{}{}",
                                    x["index"].as_u64().unwrap_or(0),
                                    x["title"].as_str().unwrap_or("?"),
                                    if x["is_reply"].as_bool().unwrap_or(false) { " (reply)" } else { "" }
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !acts.is_empty() {
                    println!("        actions: {}", acts.join(", "));
                }
                println!("        key {}", s("key"));
            }
        }
        "notify-labels" | "labels" => {
            // The T8 audit trail. Read this after a day of real traffic: every wrong
            // classification is visible next to the inputs that produced it.
            let json: String = proxy.call("NotificationLabels", &()).await?;
            let v: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap_or_default();
            if v.is_empty() {
                println!("no notifications classified yet.");
            }
            println!("{:<6} {:<28} {:<12} {:<4} {:<14} {}", "COUNT", "APP", "CATEGORY", "IMP", "CLASS", "WHY");
            for l in &v {
                println!(
                    "{:<6} {:<28} {:<12} {:<4} {:<14} {}",
                    l["count"].as_u64().unwrap_or(0),
                    l["app_name"].as_str().unwrap_or("?"),
                    l["android_category"].as_str().unwrap_or("-"),
                    l["android_importance"].as_i64().map(|i| i.to_string()).unwrap_or("-".into()),
                    l["class"].as_str().unwrap_or("?"),
                    l["reason"].as_str().unwrap_or("")
                );
            }
        }
        "notify-sync" => {
            let n: u32 = proxy.call("NotificationSync", &()).await?;
            println!("asked {n} device(s) to re-post their shade");
        }
        "dismiss" => {
            let key = std::env::args().nth(2).unwrap_or_default();
            let ok: bool = proxy.call("NotificationAction", &(&key, "dismiss", "")).await?;
            println!("{}", if ok { "dismissed" } else { "failed" });
        }
        "reply" => {
            let key = std::env::args().nth(2).unwrap_or_default();
            let text = std::env::args().skip(3).collect::<Vec<_>>().join(" ");
            let ok: bool = proxy.call("NotificationAction", &(&key, "reply", &text)).await?;
            println!("{}", if ok { "sent" } else { "failed" });
        }
        "media" => {
            // `media mute on|off` is #62's phone half: it silences the *phone's* speaker without
            // touching its level, which is the switch you want when the phone's sound is being played
            // here (`audio-in`) or when it is simply playing in the same room. The laptop's own mute
            // is `orbitctl dm mute`; they are two switches on purpose, because both ends audible is a
            // legitimate thing to want and nothing should mute either end automatically.
            let sub = std::env::args().nth(2).unwrap_or_default();
            if matches!(sub.as_str(), "mute" | "unmute") {
                let arg = std::env::args().nth(3).unwrap_or_default();
                let want = match (sub.as_str(), arg.as_str()) {
                    ("unmute", _) | ("mute", "off") | ("mute", "no") => false,
                    ("mute", "" | "on" | "yes") => true,
                    _ => {
                        eprintln!("usage: orbitctl media mute [on|off] | orbitctl media unmute");
                        std::process::exit(2);
                    }
                };
                let json: String = proxy.call("SetPhoneMute", &(want,)).await?;
                let v: serde_json::Value = serde_json::from_str(&json)?;
                if !v["ok"].as_bool().unwrap_or(false) {
                    println!("{}", v["error"].as_str().unwrap_or("failed"));
                    std::process::exit(1);
                }
                println!(
                    "asked {} to {} its music stream",
                    v["device"].as_str().unwrap_or("the phone"),
                    if want { "mute" } else { "unmute" }
                );
                // Said out loud because "sent" is not "applied" — Android can refuse a stream mute,
                // and the answer only arrives with the phone's next state packet.
                println!("`orbitctl media` shows what the phone reports back.");
                return Ok(());
            }
            let json: String = proxy.call("MediaSessions", &()).await?;
            let v: serde_json::Value = serde_json::from_str(&json)?;
            let sessions = v["sessions"].as_array().cloned().unwrap_or_default();
            if sessions.is_empty() {
                println!("no media sessions reported.");
            }
            for s in &sessions {
                let ms = |k: &str| s[k].as_i64();
                let fmt = |v: Option<i64>| match v {
                    Some(x) if x >= 0 => format!("{}:{:02}", x / 60000, (x % 60000) / 1000),
                    _ => "--:--".into(),
                };
                println!(
                    "{} {} — {}",
                    if s["playing"].as_bool().unwrap_or(false) { "|>" } else { "||" },
                    s["title"].as_str().unwrap_or("?"),
                    s["artist"].as_str().unwrap_or("?")
                );
                println!(
                    "     {}  {} / {}   [{}]",
                    s["app_name"].as_str().unwrap_or("?"),
                    fmt(ms("extrapolated_position_ms")),
                    fmt(ms("duration_ms")),
                    s["key"].as_str().unwrap_or("?")
                );
            }
            // The phone's own output, which is a different quantity from any session's volume and
            // the one `media mute` moves. Printed even with nothing playing, because a muted phone
            // with no session is exactly the state someone would be trying to explain.
            if let Some(map) = v["phone_audio"].as_object() {
                for (device, a) in map {
                    let muted = match a["muted"].as_bool() {
                        Some(true) => "muted",
                        Some(false) => "not muted",
                        // Never "not muted": an older phone build sends no flag at all.
                        None => "unknown",
                    };
                    let level = match (a["volume"].as_i64(), a["volume_max"].as_i64()) {
                        (Some(v), Some(m)) if m > 0 => format!("  step {v}/{m}"),
                        _ => String::new(),
                    };
                    println!("phone {device}: music {muted}{level}");
                    if let Some(e) = a["error"].as_str() {
                        println!("     the last mute did not take: {e}");
                    }
                }
                if !map.is_empty() {
                    println!("\nmedia mute on|off   silences the phone's own speaker, level untouched");
                }
            }
        }
        "play" | "pause" | "toggle" | "next" | "previous" => {
            // Empty key = whatever is playing, which is what a person means.
            let ok: bool = proxy.call("MediaCommand", &("", cmd.as_str(), "")).await?;
            println!("{}", if ok { "ok" } else { "failed" });
        }
        "seek" | "volume" => {
            let value = std::env::args().nth(2).unwrap_or_default();
            let ok: bool = proxy.call("MediaCommand", &("", cmd.as_str(), value.as_str())).await?;
            println!("{}", if ok { "ok" } else { "failed" });
        }
        "send" => {
            let path = std::env::args().nth(2).unwrap_or_default();
            if path.is_empty() {
                eprintln!("usage: orbitctl send <path> [device-id]");
                std::process::exit(2);
            }
            // Absolute, because the daemon's cwd is not the shell's — a relative path
            // would resolve against the systemd unit's working directory.
            let abs = std::fs::canonicalize(&path)
                .map(|p| p.display().to_string())
                .unwrap_or(path.clone());
            let device = std::env::args().nth(3).unwrap_or_default();
            let id: String = proxy.call("SendFile", &(abs.as_str(), device.as_str())).await?;
            println!("transfer {id} started — watch it with `orbitctl transfers`");
        }
        "transfers" => {
            let json: String = proxy.call("Transfers", &()).await?;
            let v: serde_json::Value = serde_json::from_str(&json)?;
            println!("destination  {}", v["destination"].as_str().unwrap_or("?"));
            let active = v["active"].as_array().cloned().unwrap_or_default();
            if active.is_empty() {
                println!("no transfer in flight");
            }
            for t in &active {
                println!(
                    "  {} {:<28} {:>5.1}%  {} / {} bytes",
                    if t["direction"] == "in" { "<-" } else { "->" },
                    t["name"].as_str().unwrap_or("?"),
                    t["pct"].as_f64().unwrap_or(0.0),
                    t["done"].as_u64().unwrap_or(0),
                    t["size"].as_u64().unwrap_or(0)
                );
            }
            let recent = v["recent"].as_array().cloned().unwrap_or_default();
            if !recent.is_empty() {
                println!("\nrecent:");
                for r in recent.iter().take(10) {
                    println!(
                        "  {} {:<28} {}",
                        if r["direction"] == "in" { "<-" } else { "->" },
                        r["name"].as_str().unwrap_or("?"),
                        r["outcome"].as_str().unwrap_or("?")
                    );
                }
            }
        }
        "cancel" => {
            let id = std::env::args().nth(2).unwrap_or_default();
            let ok: bool = proxy.call("CancelTransfer", &id.as_str()).await?;
            println!("{}", if ok { "cancel requested" } else { "no such transfer" });
        }
        "clipboard" | "clip" => {
            let json: String = proxy.call("ClipboardHistory", &()).await?;
            let v: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap_or_default();
            if v.is_empty() {
                println!("clipboard history is empty");
            }
            for (i, e) in v.iter().enumerate().take(30) {
                let text = e["text"].as_str().unwrap_or("");
                let one_line: String = text.chars().filter(|c| *c != '\n').take(70).collect();
                println!(
                    "{:>3}{} [{}] {}",
                    i,
                    if e["pinned"].as_bool().unwrap_or(false) { "*" } else { " " },
                    e["source"].as_str().unwrap_or("?"),
                    one_line
                );
            }
            // Printed only when nothing in the list came from the phone, which is the state that
            // reads as a broken feature. Once a phone entry is there the asymmetry is visible in
            // the `[source]` column and the paragraph is just noise on every invocation.
            let any_from_phone = v.iter().any(|e| e["source"].as_str() != Some("laptop"));
            if !any_from_phone {
                let note: String = proxy.call("ClipboardNote", &()).await.unwrap_or_default();
                if !note.is_empty() {
                    println!("\nnothing here came from the phone:\n  {note}");
                }
            }
        }
        "deskmedia" | "dm" => {
            let sub = std::env::args().nth(2).unwrap_or_default();
            let rest: Vec<String> = std::env::args().skip(3).collect();
            match sub.as_str() {
                "" | "list" | "status" => {
                    let j: String = proxy.call("DeskMedia", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let arr = v["players"].as_array().cloned().unwrap_or_default();
                    if arr.is_empty() {
                        println!("no MPRIS players running. Start Firefox, VLC or anything that plays media.");
                        return Ok(());
                    }
                    for p in arr {
                        let pos = p["position_us"].as_i64().unwrap_or(0) / 1_000_000;
                        let len = p["length_us"].as_i64().unwrap_or(0) / 1_000_000;
                        println!(
                            "{:<9} {:<22} {}{}",
                            p["status"].as_str().unwrap_or("?"),
                            p["identity"].as_str().unwrap_or("?").chars().take(22).collect::<String>(),
                            p["title"].as_str().unwrap_or("(nothing)").chars().take(40).collect::<String>(),
                            if len > 0 { format!("   {}:{:02}/{}:{:02}", pos / 60, pos % 60, len / 60, len % 60) }
                            else { String::new() }
                        );
                        let caps: Vec<&str> = [
                            ("pause", p["can_pause"].as_bool().unwrap_or(false)),
                            ("next", p["can_next"].as_bool().unwrap_or(false)),
                            ("seek", p["can_seek"].as_bool().unwrap_or(false)),
                        ].iter().filter(|(_, y)| *y).map(|(n, _)| *n).collect();
                        println!("          can: {}   id {}", caps.join(" "), p["id"].as_str().unwrap_or(""));
                    }
                    println!("\ndm play|pause|toggle|next|previous|stop [player] | dm seek <ms> [player] | dm volume <0-100> [player] | dm master <0-100>\n                dm mute on|off   (this laptop's speakers, level untouched)   dm muted   (read it back)\n                dm volumekeys on|off   (laptop slider in the phone's volume panel)");
                }
                "play" | "pause" | "toggle" | "next" | "previous" | "prev" | "stop" => {
                    let which = rest.first().cloned().unwrap_or_default();
                    report(
                        proxy.call::<_, _, String>("DeskMediaCommand", &(which.as_str(), sub.as_str())).await?,
                        &format!("{sub}"),
                    )?;
                }
                "seek" => {
                    let ms: i64 = match rest.first().and_then(|v| v.parse().ok()) {
                        Some(v) => v,
                        None => { println!("usage: orbitctl dm seek <milliseconds> [player]"); std::process::exit(2); }
                    };
                    let which = rest.get(1).cloned().unwrap_or_default();
                    report(proxy.call::<_, _, String>("DeskMediaSeek", &(which.as_str(), ms)).await?, "seeked")?;
                }
                // Puts a laptop slider in the phone's volume panel. Both halves of the trade are stated,
                // because the second half is the one that surprises people.
                "volumekeys" | "vk" => {
                    let on = matches!(rest.first().map(|s| s.as_str()), Some("on") | Some("yes"));
                    let off = matches!(rest.first().map(|s| s.as_str()), Some("off") | Some("no"));
                    if !on && !off {
                        println!("usage: orbitctl dm volumekeys on|off");
                        std::process::exit(2);
                    }
                    let n: u32 = proxy.call("DeskMediaVolumeKeys", &(on,)).await?;
                    if on {
                        println!("told {n} device(s): the phone's volume panel now has a laptop slider,");
                        println!("controlling the laptop's MASTER output — and nothing else. While that");
                        println!("card is the active media session the phone's volume BUTTONS also drive");
                        println!("the laptop; Android has one switch for both, so that is the trade.");
                        println!();
                        println!("The slider lives on the laptop's media card, so it appears while this");
                        println!("laptop has a player and goes away with it — start something playing if");
                        println!("it is not there. The choice itself is remembered across reboots now.");
                    } else {
                        println!("told {n} device(s): slider off, the phone keeps its volume buttons");
                    }
                    if n == 0 {
                        // Said out loud, because the choice is only recorded once a phone has been told
                        // and a silent no-op here is exactly how the setting went missing before.
                        println!("no phone was connected, so nothing was changed or remembered — run it");
                        println!("again once one is.");
                    }
                }
                // The laptop's whole output, not one player's. Kept as a separate verb rather than a
                // flag because mixing them up is the kind of mistake you only notice by ear.
                "master" | "mastervol" => {
                    let pct: f64 = match rest.first().and_then(|v| v.parse::<f64>().ok()) {
                        Some(v) => v,
                        None => { println!("usage: orbitctl dm master <0-100>"); std::process::exit(2); }
                    };
                    report(
                        proxy.call::<_, _, String>("DeskMediaMasterVolume", &(pct / 100.0,)).await?,
                        &format!("master volume {pct}%"),
                    )?;
                }
                // The laptop's own mute. `SetMasterMute` has been on the bus since the popup's
                // speaker glyph was built and had no CLI at all, which made the one surface that can
                // set it also the only one that can — so a mute made from the popup could not be
                // undone from a terminal.
                //
                // Level-preserving on purpose: `dm master 0` and this are different requests, and the
                // difference matters because "send this laptop's sound to the phone" taps the sink's
                // *monitor*, which keeps producing audio while the speakers are silent.
                "mute" | "unmute" => {
                    let arg = rest.first().map(|s| s.as_str()).unwrap_or("");
                    let want = match (sub.as_str(), arg) {
                        ("unmute", _) | ("mute", "off") | ("mute", "no") => false,
                        ("mute", "" | "on" | "yes") => true,
                        _ => {
                            println!("usage: orbitctl dm mute [on|off] | orbitctl dm unmute");
                            std::process::exit(2);
                        }
                    };
                    let ok: bool = proxy.call("SetMasterMute", &(want,)).await?;
                    if !ok {
                        println!("failed");
                        std::process::exit(1);
                    }
                    if want {
                        println!("laptop speakers muted; the level is untouched.");
                        println!("anything being sent to the phone keeps playing there.");
                    } else {
                        println!("laptop speakers unmuted.");
                    }
                }
                // What the master output is doing now — the level and the mute, which are two
                // independent facts and were only readable from D-Bus.
                "muted" | "mastervolume" => {
                    let j: String = proxy.call("MasterVolume", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    match (v["level"].as_f64(), v["muted"].as_bool()) {
                        (Some(l), Some(m)) => println!(
                            "laptop output: {:.0}%{}",
                            l * 100.0,
                            if m { "  [muted]" } else { "" }
                        ),
                        _ => println!("{}", v["error"].as_str().unwrap_or("wpctl said nothing")),
                    }
                }
                "volume" | "vol" => {
                    let pct: f64 = match rest.first().and_then(|v| v.parse::<f64>().ok()) {
                        Some(v) => v,
                        None => { println!("usage: orbitctl dm volume <0-100> [player] | dm master <0-100>\n                dm volumekeys on|off   (laptop slider in the phone's volume panel)"); std::process::exit(2); }
                    };
                    let which = rest.get(1).cloned().unwrap_or_default();
                    // MPRIS volume is 0.0-1.0; the CLI takes a percentage because that is what people mean.
                    report(
                        proxy.call::<_, _, String>("DeskMediaVolume", &(which.as_str(), pct / 100.0)).await?,
                        &format!("volume {pct}%"),
                    )?;
                }
                other => {
                    println!("unknown: dm {other}");
                    println!("dm | play | pause | toggle | next | previous | stop | seek <ms> | volume <0-100>");
                    println!("     master <0-100> | mute on|off | muted | volumekeys on|off");
                    std::process::exit(2);
                }
            }
        }
        "link" | "links" => {
            let sub = std::env::args().nth(2).unwrap_or_default();
            let rest: Vec<String> = std::env::args().skip(3).collect();
            match sub.as_str() {
                "" | "list" => {
                    let j: String = proxy.call("Links", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!(
                        "auto-open: {}   {} received, {} sent",
                        if v["auto_open"].as_bool().unwrap_or(false) { "on" } else { "off" },
                        v["received"].as_u64().unwrap_or(0),
                        v["sent"].as_u64().unwrap_or(0),
                    );
                    let arr = v["recent"].as_array().cloned().unwrap_or_default();
                    if arr.is_empty() {
                        println!("\nno links yet. `orbitctl link send <url>` sends one to the phone.");
                        return Ok(());
                    }
                    println!();
                    for l in arr.iter().take(20) {
                        println!(
                            "  {:<7} {:<7} {}",
                            l["from"].as_str().unwrap_or("?"),
                            if l["opened"].as_bool().unwrap_or(false) { "opened" } else { "" },
                            l["url"].as_str().unwrap_or("").chars().take(72).collect::<String>()
                        );
                        // The page title on its own line when there is one. It is the half of a shared link
                        // a person can actually read, and the list was throwing it away.
                        let title = l["title"].as_str().unwrap_or("");
                        if !title.is_empty() {
                            println!("  {:<15} {}", "", title.chars().take(72).collect::<String>());
                        }
                    }
                }
                "send" => {
                    let url = rest.first().cloned().unwrap_or_default();
                    let title = rest.iter().skip(1).cloned().collect::<Vec<_>>().join(" ");
                    if url.is_empty() {
                        println!("usage: orbitctl link send <url> [title...]");
                        std::process::exit(2);
                    }
                    report(
                        proxy.call::<_, _, String>("LinkSend", &(url.as_str(), title.as_str())).await?,
                        "sent to the phone",
                    )?;
                }
                "auto" => {
                    let on = matches!(rest.first().map(|s| s.as_str()), Some("on" | "yes" | "true" | "1"));
                    let _: bool = proxy.call("LinksSetAutoOpen", &(on,)).await?;
                    println!(
                        "links from the phone will {} open here",
                        if on { "now" } else { "no longer automatically" }
                    );
                }
                other => {
                    println!("unknown: link {other}");
                    println!("link | link send <url> [title] | link auto on|off");
                    std::process::exit(2);
                }
            }
        }
        "notes" | "note" => {
            let sub = std::env::args().nth(2).unwrap_or_default();
            let rest: Vec<String> = std::env::args().skip(3).collect();
            match sub.as_str() {
                "" | "list" => {
                    let j: String = proxy.call("Notes", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let arr = v["notes"].as_array().cloned().unwrap_or_default();
                    if arr.is_empty() {
                        println!("no notes. `orbitctl notes add \"buy milk\"` makes one.");
                        return Ok(());
                    }
                    for n in arr {
                        let text = n["text"].as_str().unwrap_or("");
                        let first = text.lines().next().unwrap_or("");
                        let extra = text.lines().count().saturating_sub(1);
                        println!(
                            "{} {:<14} {}{}",
                            if n["pinned"].as_bool().unwrap_or(false) { "*" } else { " " },
                            n["id"].as_str().unwrap_or("?"),
                            first.chars().take(58).collect::<String>(),
                            if extra > 0 { format!("   (+{extra} more line(s))") } else { String::new() }
                        );
                    }
                    println!("\nnotes add <text> | show <id> | edit <id> <text> | pin <id> | rm <id>");
                }
                "show" => {
                    let j: String = proxy.call("Notes", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let needle = rest.first().cloned().unwrap_or_default();
                    let found = v["notes"].as_array().cloned().unwrap_or_default().into_iter()
                        .find(|n| n["id"].as_str() == Some(needle.as_str()));
                    match found {
                        Some(n) => println!("{}", n["text"].as_str().unwrap_or("")),
                        None => { println!("no note '{needle}'"); std::process::exit(1); }
                    }
                }
                "add" | "new" => {
                    let text = rest.join(" ");
                    if text.trim().is_empty() {
                        println!("usage: orbitctl notes add <text...>");
                        std::process::exit(2);
                    }
                    let j: String = proxy.call("NoteAdd", &(text.as_str(),)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if v["ok"].as_bool().unwrap_or(false) {
                        println!("added {}", v["note"]["id"].as_str().unwrap_or("?"));
                    } else {
                        println!("{}", v["error"].as_str().unwrap_or("failed"));
                        std::process::exit(1);
                    }
                }
                "edit" => {
                    let id = rest.first().cloned().unwrap_or_default();
                    let text = rest.iter().skip(1).cloned().collect::<Vec<_>>().join(" ");
                    if id.is_empty() || text.trim().is_empty() {
                        println!("usage: orbitctl notes edit <id> <text...>");
                        std::process::exit(2);
                    }
                    report(proxy.call::<_, _, String>("NoteEdit", &(id.as_str(), text.as_str())).await?, "edited")?;
                }
                "rm" | "delete" => {
                    let id = rest.first().cloned().unwrap_or_default();
                    if id.is_empty() {
                        println!("usage: orbitctl notes rm <id or text fragment>");
                        std::process::exit(2);
                    }
                    report(proxy.call::<_, _, String>("NoteDelete", &(id.as_str(),)).await?, "deleted")?;
                }
                "pin" | "unpin" => {
                    let id = rest.first().cloned().unwrap_or_default();
                    if id.is_empty() {
                        println!("usage: orbitctl notes {sub} <id>");
                        std::process::exit(2);
                    }
                    let on = sub == "pin";
                    report(
                        proxy.call::<_, _, String>("NotePin", &(id.as_str(), on)).await?,
                        if on { "pinned" } else { "unpinned" },
                    )?;
                }
                other => {
                    println!("unknown: notes {other}");
                    println!("notes | add <text> | show <id> | edit <id> <text> | pin <id> | unpin <id> | rm <id>");
                    std::process::exit(2);
                }
            }
        }
        "phone" => {
            let sub = std::env::args().nth(2).unwrap_or_default();
            let rest: Vec<String> = std::env::args().skip(3).collect();
            match sub.as_str() {
                "" | "status" => {
                    let j: String = proxy.call("PhoneStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if !v["available"].as_bool().unwrap_or(false) {
                        println!("cannot control the phone: {}", v["reason"].as_str().unwrap_or("?"));
                        std::process::exit(1);
                    }
                    println!("device  : {}", v["serial"].as_str().unwrap_or("?"));
                    if let Some(s) = v["screen"].as_object() {
                        println!("screen  : {}x{}", s["width"], s["height"]);
                    }
                    println!("events  : {}", v["events_sent"].as_u64().unwrap_or(0));
                    println!("\n{}", v["how"].as_str().unwrap_or(""));
                    println!("{}", v["latency"].as_str().unwrap_or(""));
                    println!("\nphone tap X Y | swipe X1 Y1 X2 Y2 [ms] | key <name> | type <text> | wake");
                }
                "tap" => {
                    let (x, y) = match (rest.first().and_then(|v| v.parse::<i32>().ok()),
                                        rest.get(1).and_then(|v| v.parse::<i32>().ok())) {
                        (Some(x), Some(y)) => (x, y),
                        _ => { println!("usage: orbitctl phone tap <x> <y>"); std::process::exit(2); }
                    };
                    report(proxy.call::<_, _, String>("PhoneTap", &(x, y)).await?, &format!("tapped {x},{y}"))?;
                }
                "swipe" => {
                    let n: Vec<i32> = rest.iter().filter_map(|v| v.parse().ok()).collect();
                    if n.len() < 4 {
                        println!("usage: orbitctl phone swipe <x1> <y1> <x2> <y2> [ms]");
                        std::process::exit(2);
                    }
                    let ms = n.get(4).copied().unwrap_or(300).max(0) as u32;
                    report(
                        proxy.call::<_, _, String>("PhoneSwipe", &(n[0], n[1], n[2], n[3], ms)).await?,
                        &format!("swiped {},{} -> {},{} over {}ms", n[0], n[1], n[2], n[3], ms),
                    )?;
                }
                "key" => {
                    let name = rest.first().cloned().unwrap_or_default();
                    if name.is_empty() {
                        println!("usage: orbitctl phone key <back|home|enter|…|keycode>");
                        std::process::exit(2);
                    }
                    report(proxy.call::<_, _, String>("PhoneKey", &(name.as_str(),)).await?, &format!("pressed {name}"))?;
                }
                "type" => {
                    let text = rest.join(" ");
                    if text.is_empty() {
                        println!("usage: orbitctl phone type <text...>");
                        std::process::exit(2);
                    }
                    report(proxy.call::<_, _, String>("PhoneType", &(text.as_str(),)).await?, "typed")?;
                }
                "wake" => {
                    report(proxy.call::<_, _, String>("PhoneWake", &()).await?, "woke the phone")?;
                }
                other => {
                    println!("unknown: phone {other}");
                    println!("phone status | tap X Y | swipe X1 Y1 X2 Y2 [ms] | key <name> | type <text> | wake");
                    std::process::exit(2);
                }
            }
        }
        // ── phone calls ─────────────────────────────────────────────────────
        //
        // Every action is refused unless the phone's own call state allows it, and the refusal
        // arrives as a D-Bus error carrying the reason. That is not defensive padding: the key that
        // answers a call is a media button when nothing is ringing, and on some phones a media
        // button with no call redials the last number.
        "call" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match sub.as_str() {
                "" | "status" => {
                    let j: String = proxy.call("CallStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    match v["state"].as_str().unwrap_or("unknown") {
                        "ringing" => println!(
                            "RINGING : {}",
                            v["who"].as_str().unwrap_or(
                                "caller unknown — no call notification has arrived from the phone"
                            )
                        ),
                        "in-call" => println!(
                            "on a call: {}",
                            v["who"].as_str().unwrap_or("with whom is unknown")
                        ),
                        "idle" => println!("no call. The phone is idle."),
                        _ => println!(
                            "call state UNKNOWN: {}",
                            v["error"].as_str().unwrap_or("no reason given")
                        ),
                    }
                    if let Some(d) = v["detail"].as_str().filter(|d| !d.is_empty()) {
                        println!("          {d}");
                    }
                    let can = &v["can"];
                    let yn = |b: bool| if b { "yes" } else { "no" };
                    println!(
                        "allowed : answer {}  reject {}  hangup {}  silence {}",
                        yn(can["answer"].as_bool().unwrap_or(false)),
                        yn(can["reject"].as_bool().unwrap_or(false)),
                        yn(can["hangup"].as_bool().unwrap_or(false)),
                        yn(can["silence"].as_bool().unwrap_or(false)),
                    );
                    let a = &v["acted"];
                    println!(
                        "so far  : answered {}  rejected {}  hung up {}  silenced {}  refused {}",
                        a["answered"].as_u64().unwrap_or(0),
                        a["rejected"].as_u64().unwrap_or(0),
                        a["hung_up"].as_u64().unwrap_or(0),
                        a["silenced"].as_u64().unwrap_or(0),
                        a["refused"].as_u64().unwrap_or(0),
                    );
                    // Which half is doing the work, because "it needs the cable" stopped being a
                    // property of the feature and became a property of a grant on the phone.
                    println!(
                        "route   : by the phone {}  by the cable {}",
                        a["via_phone"].as_u64().unwrap_or(0),
                        a["via_cable"].as_u64().unwrap_or(0),
                    );
                    let route = &v["phone_route"];
                    if let Some(t) = route["answer_reject_hangup"].as_str() {
                        println!("          answer/reject/hangup: {t}");
                    }
                    if let Some(t) = route["silence"].as_str() {
                        println!("          silence: {t}");
                    }
                    if v["silenced"].as_bool().unwrap_or(false) {
                        println!("ringer  : silenced for this call. The phone puts it back itself when the call ends.");
                    }
                    // Which of the three sources actually answered, before the paragraph about
                    // all three. This is the line somebody reads when they want to know whether
                    // pulling the cable out would change what they are looking at — and until the
                    // state stopped coming from ADB, there was nothing to print here.
                    if let Some(from) = v["state_from"].as_str() {
                        match v["state_age_secs"].as_u64() {
                            Some(age) => println!("source  : {from} ({age}s ago)"),
                            None => println!("source  : {from}"),
                        }
                    }
                    println!("\nstate   : {}", v["state_source"].as_str().unwrap_or(""));
                    if let Some(t) = v["stuck_state"].as_str() {
                        println!("timeout : {t}");
                    }
                    println!("caller  : {}", v["who_source"].as_str().unwrap_or(""));
                    // Answered directly, because it was asked directly: no, hang up does not work
                    // without the cable, and finding that out mid-call is the worst way to learn it.
                    println!("cable   : {}", v["needs_cable"].as_str().unwrap_or(""));
                }
                "answer" | "reject" | "hangup" => {
                    let method = match sub.as_str() {
                        "answer" => "CallAnswer",
                        "reject" => "CallReject",
                        _ => "CallHangup",
                    };
                    match proxy.call::<_, _, String>(method, &()).await {
                        Ok(j) => {
                            let v: serde_json::Value = serde_json::from_str(&j).unwrap_or_default();
                            let who = v["who"].as_str().unwrap_or("the call");
                            let did = match sub.as_str() {
                                "answer" => "answered",
                                "reject" => "rejected",
                                _ => "hung up",
                            };
                            println!(
                                "{did} — {who}  (keycode {} sent to the phone)",
                                v["keycode"].as_u64().unwrap_or(0)
                            );
                        }
                        Err(e) => {
                            // The reason is the whole value here: it says what the phone is
                            // actually doing and which command would have worked instead.
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }
                // What happens to *this laptop's* audio when the phone rings, as opposed to what
                // the phone does with the call. Printed rather than merely toggled, because the
                // question people ask about it is "is it on, and is it holding my volume down now".
                "duck" => {
                    let want = std::env::args().nth(3).unwrap_or_default();
                    // `test` asks the *phone* to hold a call's audio mode for a few seconds. It is
                    // the real trigger, not a simulation of it, which is the only way to see this
                    // work without waiting for somebody to ring.
                    if want == "test" {
                        let phase = std::env::args().nth(4).unwrap_or_else(|| "in-call".into());
                        let ms: u64 = std::env::args().nth(5).and_then(|m| m.parse().ok()).unwrap_or(8000);
                        match proxy.call::<_, _, String>("CallDuckTest", &(phase.as_str(), ms)).await {
                            Ok(_) => {
                                println!(
                                    "asked the phone to hold its audio mode at '{phase}' for {ms} ms."
                                );
                                println!("Watch it with: wpctl get-volume @DEFAULT_AUDIO_SINK@");
                            }
                            Err(e) => {
                                println!("{}", dbus_reason(&e));
                                std::process::exit(1);
                            }
                        }
                        return Ok(());
                    }
                    if want == "floor" {
                        let pct: f64 = match std::env::args().nth(4).and_then(|v| v.parse().ok()) {
                            Some(p) => p,
                            None => {
                                println!("usage: orbitctl call duck floor <5-90>");
                                println!();
                                println!("Where a call parks the laptop's volume. It is a ceiling, not");
                                println!("a target: a laptop already quieter than this is left alone.");
                                std::process::exit(2);
                            }
                        };
                        match proxy.call::<_, _, String>("CallDuckFloor", &(pct / 100.0,)).await {
                            Ok(j) => {
                                let v: serde_json::Value = serde_json::from_str(&j).unwrap_or_default();
                                println!(
                                    "a call will now take the laptop down to {:.0}%",
                                    v["floor"].as_f64().unwrap_or(0.0) * 100.0
                                );
                            }
                            Err(e) => {
                                println!("{}", dbus_reason(&e));
                                std::process::exit(1);
                            }
                        }
                        return Ok(());
                    }
                    let j: String = match want.as_str() {
                        "on" | "off" => proxy.call("CallDuck", &(want == "on",)).await?,
                        "" | "status" => {
                            let all: String = proxy.call("CallStatus", &()).await?;
                            let v: serde_json::Value = serde_json::from_str(&all)?;
                            v["duck"].to_string()
                        }
                        other => {
                            println!("unknown: call duck {other}");
                            println!(
                                "usage: orbitctl call duck [on|off|floor <5-90>|test [ringing|in-call] [ms]]"
                            );
                            std::process::exit(2);
                        }
                    };
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!(
                        "media duck : {}",
                        if v["enabled"].as_bool().unwrap_or(false) { "on" } else { "OFF" }
                    );
                    println!("phone      : {}", v["phase"].as_str().unwrap_or("?"));
                    println!(
                        "floor      : {:.0}%  (a ceiling for the duck, never a level to raise to)",
                        v["floor"].as_f64().unwrap_or(0.0) * 100.0
                    );
                    match v["holding"].as_object() {
                        Some(h) => {
                            let back = h["restore_volume_to"].as_f64().unwrap_or(0.0) * 100.0;
                            if h["volume_already_back"].as_bool().unwrap_or(false) {
                                println!("holding    : the call is up, volume already back at {back:.0}%");
                            } else {
                                println!(
                                    "holding    : volume is down, and goes back to {back:.0}% when the \
                                     call ends"
                                );
                            }
                            let paused = h["paused"].as_array().cloned().unwrap_or_default();
                            if paused.is_empty() {
                                println!("             nothing was paused");
                            } else {
                                for pl in paused {
                                    println!("             paused {}", pl.as_str().unwrap_or(""));
                                }
                            }
                        }
                        None => println!("holding    : nothing — the laptop's audio is untouched"),
                    }
                    let a = &v["acted"];
                    println!(
                        "so far     : ducked {}  paused {}  restored {}",
                        a["ducked"].as_u64().unwrap_or(0),
                        a["paused"].as_u64().unwrap_or(0),
                        a["restored"].as_u64().unwrap_or(0),
                    );
                    println!("\n{}", v["how"].as_str().unwrap_or(""));
                    println!("{}", v["switch"].as_str().unwrap_or(""));
                }
                other => {
                    println!("unknown: call {other}");
                    println!(
                        "usage: orbitctl call status | answer | reject | hangup | duck [on|off|floor|test]"
                    );
                    std::process::exit(2);
                }
            }
        }

        "commands" | "cmd" => {
            let sub = std::env::args().nth(2).unwrap_or_default();
            match sub.as_str() {
                "" | "list" => {
                    let j: String = proxy.call("Commands", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("defined in {}", v["file"].as_str().unwrap_or("?"));
                    for p in v["problems"].as_array().cloned().unwrap_or_default() {
                        println!("  problem: {}", p.as_str().unwrap_or(""));
                    }
                    let arr = v["commands"].as_array().cloned().unwrap_or_default();
                    if arr.is_empty() {
                        println!("\nno commands. Edit the file above, then `orbitctl commands reload`.");
                        return Ok(());
                    }
                    println!();
                    for c in arr {
                        println!(
                            "  {:<16} {:<28} {}{}",
                            c["id"].as_str().unwrap_or("?"),
                            c["name"].as_str().unwrap_or(""),
                            if c["shell"].as_bool().unwrap_or(false) {
                                format!("sh -c {:?}", c["command"].as_str().unwrap_or(""))
                            } else {
                                c["argv"].as_array().map(|a| {
                                    a.iter().map(|x| x.as_str().unwrap_or("").to_string())
                                        .collect::<Vec<_>>().join(" ")
                                }).unwrap_or_default()
                            },
                            if c["confirm"].as_bool().unwrap_or(false) { "   (confirm)" } else { "" }
                        );
                    }
                    println!("\n{} run, {} refused this session",
                        v["ran"].as_u64().unwrap_or(0), v["refused"].as_u64().unwrap_or(0));
                }
                "reload" => {
                    let j: String = proxy.call("CommandsReload", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let n = v["commands"].as_array().map(|a| a.len()).unwrap_or(0);
                    println!("loaded {n} command(s); the phone has been told");
                    for p in v["problems"].as_array().cloned().unwrap_or_default() {
                        println!("  problem: {}", p.as_str().unwrap_or(""));
                    }
                }
                "run" => {
                    let id = std::env::args().nth(3).unwrap_or_default();
                    if id.is_empty() {
                        println!("usage: orbitctl commands run <id>");
                        std::process::exit(2);
                    }
                    let j: String = proxy.call("CommandRun", &(id.as_str(),)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() {
                        println!("{e}");
                        std::process::exit(1);
                    }
                    println!("exit {}", v["exit"].as_i64().unwrap_or(-1));
                    for (label, key) in [("stdout", "stdout"), ("stderr", "stderr")] {
                        if let Some(t) = v[key].as_str().filter(|t| !t.is_empty()) {
                            println!("--- {label} ---\n{t}");
                        }
                    }
                    if !v["ok"].as_bool().unwrap_or(false) {
                        std::process::exit(1);
                    }
                }
                other => {
                    println!("unknown: commands {other}");
                    println!("commands | commands reload | commands run <id>");
                    std::process::exit(2);
                }
            }
        }
        "photos" | "photo" => {
            let sub = std::env::args().nth(2).unwrap_or_default();
            match sub.as_str() {
                "" | "list" => {
                    let j: String = proxy.call("Photos", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let arr = v["recent"].as_array().cloned().unwrap_or_default();
                    println!(
                        "auto-fetch: {}   {} seen, {} fetched",
                        if v["auto_fetch"].as_bool().unwrap_or(false) { "on" } else { "off" },
                        v["seen"].as_u64().unwrap_or(0),
                        v["fetched"].as_u64().unwrap_or(0),
                    );
                    if arr.is_empty() {
                        println!("\nno photos yet. `orbitctl photos refresh` asks the phone for recent ones.");
                        return Ok(());
                    }
                    println!();
                    for p in arr {
                        println!(
                            "{:>10}  {:<26} {:>6} KB  {}x{}  {}{}",
                            p["id"].as_i64().unwrap_or(0),
                            p["name"].as_str().unwrap_or("?").chars().take(26).collect::<String>(),
                            p["bytes"].as_u64().unwrap_or(0) / 1024,
                            p["width"].as_u64().unwrap_or(0),
                            p["height"].as_u64().unwrap_or(0),
                            p["bucket"].as_str().unwrap_or(""),
                            match p["local_path"].as_str() {
                                Some(path) => format!("  -> {path}"),
                                None => String::new(),
                            }
                        );
                    }
                    println!("\norbitctl photos get <id>    orbitctl photos auto on|off");
                }
                "refresh" => {
                    let limit: u32 = std::env::args().nth(3).and_then(|v| v.parse().ok()).unwrap_or(30);
                    let _: bool = proxy.call("PhotosRefresh", &(limit,)).await?;
                    println!("asked the phone for the {limit} most recent photos");
                }
                "get" | "fetch" => {
                    let id: i64 = match std::env::args().nth(3).and_then(|v| v.parse().ok()) {
                        Some(i) => i,
                        None => { println!("usage: orbitctl photos get <id>"); std::process::exit(2); }
                    };
                    let j: String = proxy.call("PhotoFetch", &(id,)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if v["ok"].as_bool().unwrap_or(false) {
                        println!("asked for photo {id}; it will land in ~/Pictures/Orbit");
                    } else {
                        println!("{}", v["error"].as_str().unwrap_or("failed"));
                        std::process::exit(1);
                    }
                }
                "auto" => {
                    let on = matches!(
                        std::env::args().nth(3).unwrap_or_default().as_str(),
                        "on" | "yes" | "true" | "1"
                    );
                    let _: bool = proxy.call("PhotosSetAuto", &(on,)).await?;
                    if on {
                        println!("auto-fetch on — every new photo's original will transfer automatically.");
                        println!("On mobile data that is several MB per shot.");
                    } else {
                        println!("auto-fetch off — only thumbnails arrive until you ask for an original.");
                    }
                }
                other => {
                    println!("unknown: photos {other}");
                    println!("photos | photos refresh [n] | photos get <id> | photos auto on|off");
                    std::process::exit(2);
                }
            }
        }
        // `ring --silent` does everything a ring does except make a noise: it still vibrates, still raises
        // the full-screen slide-to-stop prompt, and still restores the alarm volume afterwards. It is for
        // checking the feature works without filling a room with an alarm tone.
        // `watch` rather than `search`: the verb people reach for is "watch this", and `search` alone
        // would read as searching Orbit's own data rather than YouTube.
        "watch" => {
            let sub = std::env::args().nth(2).unwrap_or_default();
            match sub.as_str() {
                "" | "status" => {
                    let j: String = proxy.call("WatchStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("searches : {}", v["searches"].as_u64().unwrap_or(0));
                    println!("opened   : {}", v["opened"].as_u64().unwrap_or(0));
                    println!(
                        "solo     : {}",
                        if v["solo"].as_bool().unwrap_or(false) {
                            "on — starting one pauses the others"
                        } else {
                            "off — several can play at once"
                        }
                    );
                    println!("same tab : {}", v["same_tab"].as_str().unwrap_or(""));
                    println!();
                    println!("orbitctl watch <query>      search and list the top hits");
                    println!("orbitctl watch play <id>    open one in a browser tab");
                    println!("orbitctl watch solo on|off  whether starting one pauses the others");
                }
                "solo" => {
                    let on = matches!(std::env::args().nth(3).as_deref(), Some("on"));
                    let j: String = proxy.call("WatchSolo", &(on,)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!(
                        "{}",
                        if v["solo"].as_bool().unwrap_or(false) {
                            "on — starting one pauses the others"
                        } else {
                            "off — several can play at once"
                        }
                    );
                }
                "play" => {
                    let id = std::env::args().nth(3).unwrap_or_default();
                    if id.is_empty() {
                        println!("orbitctl watch play <video-id>");
                        std::process::exit(2);
                    }
                    // `--same-tab` asks for the tab Orbit opened last time to be pointed at this
                    // video instead of a new one being opened. It needs the browser extension: the
                    // extension is the only thing that can watch a tab close and forget it.
                    let same_tab = std::env::args().any(|a| a == "--same-tab" || a == "-s");
                    match proxy.call::<_, _, String>("WatchPlay", &(id.as_str(), same_tab)).await {
                        Ok(j) => {
                            let v: serde_json::Value = serde_json::from_str(&j).unwrap_or_default();
                            println!("opened {}", v["url"].as_str().unwrap_or(&id));
                            // What actually happened, never what was requested.
                            match (same_tab, v["same_tab"].as_bool().unwrap_or(false)) {
                                (_, true) => println!("(reused the tab Orbit already owns)"),
                                (true, false) => println!(
                                    "(a NEW tab — the Orbit browser extension is not reporting, so \
                                     there was no tab to reuse. `orbitctl watch` shows whether it is)"
                                ),
                                (false, false) => println!(
                                    "(a new tab. Add --same-tab to reuse the one Orbit already owns)"
                                ),
                            }
                        }
                        Err(e) => {
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }
                _ => {
                    // Everything else is the query itself, so `orbitctl watch jogi ji dheere dheere`
                    // works without quoting — which is how anyone would actually type it.
                    let query = std::env::args().skip(2).collect::<Vec<_>>().join(" ");
                    match proxy.call::<_, _, String>("WatchSearch", &(query.as_str(), 5u32)).await {
                        Ok(j) => {
                            let v: serde_json::Value = serde_json::from_str(&j)?;
                            let empty = vec![];
                            let hits = v["hits"].as_array().unwrap_or(&empty);
                            for (i, h) in hits.iter().enumerate() {
                                let secs = h["secs"].as_u64();
                                let len = match secs {
                                    Some(s) => format!("{}:{:02}", s / 60, s % 60),
                                    None => "live".to_string(),
                                };
                                println!(
                                    "{}. {:>5}  {}",
                                    i + 1,
                                    len,
                                    h["title"].as_str().unwrap_or("?")
                                );
                                println!(
                                    "         {}  ·  {}",
                                    h["channel"].as_str().unwrap_or("?"),
                                    h["id"].as_str().unwrap_or("?")
                                );
                            }
                            if !hits.is_empty() {
                                println!();
                                println!(
                                    "orbitctl watch play {}   to play the first",
                                    hits[0]["id"].as_str().unwrap_or("")
                                );
                            }
                        }
                        Err(e) => {
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }
            }
        }
        "ring-silent" => {
            let j: String = proxy.call("RingPhoneSilent", &()).await?;
            let v: serde_json::Value = serde_json::from_str(&j)?;
            if v["ok"].as_bool().unwrap_or(false) {
                println!("the phone is ringing silently — it will vibrate and show the stop screen");
            } else {
                println!("{}", v["error"].as_str().unwrap_or("could not ring the phone"));
                std::process::exit(1);
            }
        }
        "ring" | "findphone" => {
            let arg = std::env::args().nth(2).unwrap_or_default();
            if arg == "stop" {
                let j: String = proxy.call("StopRinging", &()).await?;
                let v: serde_json::Value = serde_json::from_str(&j)?;
                if v["ok"].as_bool().unwrap_or(false) {
                    println!("told the phone to stop ringing");
                } else {
                    println!("{}", v["error"].as_str().unwrap_or("failed"));
                    std::process::exit(1);
                }
            } else {
                let j: String = proxy.call("RingPhone", &()).await?;
                let v: serde_json::Value = serde_json::from_str(&j)?;
                if v["ok"].as_bool().unwrap_or(false) {
                    println!("the phone is ringing — it overrides silent mode, and stops itself after");
                    println!("a minute. `orbitctl ring stop` to silence it now.");
                } else {
                    println!("{}", v["error"].as_str().unwrap_or("failed"));
                    std::process::exit(1);
                }
            }
        }
        // The other half of find-my-phone. `ring` tells you the phone is somewhere near; this tells
        // you which way to walk. Polled rather than streamed: the daemon holds the smoothing state and
        // this just redraws a line, which keeps the D-Bus surface free of a long-lived call.
        "hunt" | "warmer" => {
            let sub = std::env::args().nth(2).unwrap_or_default();
            if sub == "stop" {
                let _: String = proxy.call("HuntStop", &()).await?;
                println!("stopped hunting; the phone's beacon is switched off again");
                return Ok(());
            }
            let j: String = proxy.call("HuntStart", &()).await?;
            let v: serde_json::Value = serde_json::from_str(&j)?;
            if !v["ok"].as_bool().unwrap_or(false) {
                eprintln!("{}", v["error"].as_str().unwrap_or("could not start hunting"));
                std::process::exit(1);
            }
            println!("Hunting. Walk slowly, and follow the direction rather than the number.");
            println!();
            println!("This is signal strength, not distance. A wall, a cushion or your own body");
            println!("changes it by as much as halving the range does, and turning the phone over");
            println!("changes it too — so it says warmer/colder and never metres.");
            println!("Ctrl-C to stop and switch the phone's beacon off.");
            println!();
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(400));
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let j: String = proxy.call("HuntReading", &()).await?;
                        let r: serde_json::Value = serde_json::from_str(&j)?;
                        // \r plus a clear-to-end-of-line, so a shorter line never leaves the tail of a
                        // longer one behind — which reads as a stuck value.
                        print!("\r\x1b[2K{}", render_hunt(&r));
                        use std::io::Write as _;
                        let _ = std::io::stdout().flush();
                    }
                    _ = tokio::signal::ctrl_c() => {
                        // Must stop the beacon. Leaving it advertising is a silent battery drain on a
                        // phone the user has just finished looking for.
                        let _: String = proxy.call("HuntStop", &()).await?;
                        println!();
                        println!("stopped hunting; the phone's beacon is switched off again");
                        break;
                    }
                }
            }
        }
        "sms" | "messages" => {
            let sub = std::env::args().nth(2).unwrap_or_default();
            match sub.as_str() {
                // `orbitctl sms` with nothing else: ask, wait briefly, then show the list.
                "" | "list" => {
                    let before: String = proxy.call("SmsConversations", &()).await?;
                    let _: bool = proxy.call("SmsRefresh", &()).await?;
                    // Polled, not slept. A fixed wait was wrong in both directions: 1.2s was too short
                    // on the first run — the phone answered at 400ms but the daemon had not stored it
                    // yet, so the list printed empty and looked like a permission problem — and it is
                    // pure delay once the answer is already in. This returns as soon as the list
                    // changes, and gives up with something honest to say.
                    // Waits for the list to *change*, not merely to be non-empty. Getting that wrong
                    // showed the previous list: a cached list is already non-empty, so the loop exited
                    // immediately and a thread created seconds earlier was missing — which read as the
                    // message never having been sent.
                    let mut v: serde_json::Value = serde_json::from_str(&before)?;
                    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2500);
                    loop {
                        let j: String = proxy.call("SmsConversations", &()).await?;
                        if j != before {
                            v = serde_json::from_str(&j)?;
                            break;
                        }
                        if std::time::Instant::now() >= deadline {
                            // Unchanged after the deadline is a legitimate answer — nothing new has
                            // arrived — so show what we have rather than claiming a failure.
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    }
                    let arr = v.as_array().cloned().unwrap_or_default();
                    if arr.is_empty() {
                        println!("no conversations.");
                        println!("If the phone is connected, it may not have SMS permission yet:");
                        println!("  Settings -> Apps -> Orbit -> Permissions -> SMS");
                        return Ok(());
                    }
                    for c in arr {
                        let who = c["name"].as_str().filter(|n| !n.trim().is_empty())
                            .unwrap_or_else(|| c["address"].as_str().unwrap_or("?"));
                        let unread = c["unread"].as_u64().unwrap_or(0);
                        println!(
                            "{:>8}  {:<22} {}{}",
                            c["thread_id"].as_i64().unwrap_or(0),
                            who.chars().take(22).collect::<String>(),
                            c["snippet"].as_str().unwrap_or("").lines().next().unwrap_or(""),
                            if unread > 0 { format!("   ({unread} unread)") } else { String::new() }
                        );
                    }
                    println!("\norbitctl sms read <id|name>   orbitctl sms send <id|name|number> <text>");
                }
                "read" | "show" => {
                    let who = std::env::args().nth(3).unwrap_or_default();
                    if who.is_empty() {
                        println!("usage: orbitctl sms read <thread id, contact name or number>");
                        std::process::exit(2);
                    }
                    // Resolve against the list we hold, so a name works and an ambiguous one is refused.
                    let j: String = proxy.call("SmsConversations", &()).await?;
                    let convs: serde_json::Value = serde_json::from_str(&j)?;
                    let thread = resolve_sms_thread(&convs, &who);
                    let id = match thread {
                        Ok(id) => id,
                        Err(e) => { println!("{e}"); std::process::exit(1); }
                    };
                    let _: bool = proxy.call("SmsFetchThread", &(id, 0i64)).await?;
                    // Same reasoning as the conversation list: wait for the answer, not for a guess at
                    // how long the answer takes.
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
                    let arr = loop {
                        let j: String = proxy.call("SmsMessages", &(id,)).await?;
                        let msgs: serde_json::Value = serde_json::from_str(&j)?;
                        let arr = msgs.as_array().cloned().unwrap_or_default();
                        if !arr.is_empty() || std::time::Instant::now() >= deadline {
                            break arr;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    };
                    if arr.is_empty() {
                        println!("no messages fetched for thread {id}.");
                        return Ok(());
                    }
                    for m in arr {
                        let mine = m["from_me"].as_bool().unwrap_or(false);
                        println!(
                            "{}  {}",
                            if mine { "you >" } else { "them >" },
                            m["body"].as_str().unwrap_or("")
                        );
                    }
                    let _: bool = proxy.call("SmsMarkRead", &(id,)).await?;
                }
                "send" => {
                    let to = std::env::args().nth(3).unwrap_or_default();
                    let text: Vec<String> = std::env::args().skip(4).collect();
                    if to.is_empty() || text.is_empty() {
                        println!("usage: orbitctl sms send <thread id, name or number> <text...>");
                        std::process::exit(2);
                    }
                    // If it is not a bare number, ask the phone to look the name up in contacts first.
                    // Without this, the very first message to someone — the case with no SMS thread yet
                    // — could not be addressed by name at all.
                    let looks_numeric = to.chars().filter(|c| c.is_ascii_digit()).count() >= 5
                        && to.chars().all(|c| c.is_ascii_digit() || "+-() ".contains(c));
                    if !looks_numeric {
                        let _: bool = proxy.call("SmsFindContact", &(to.as_str(),)).await?;
                        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                        loop {
                            let j: String = proxy.call("SmsContacts", &()).await?;
                            let v: serde_json::Value = serde_json::from_str(&j)?;
                            let ready = v["query"].as_str().unwrap_or("").eq_ignore_ascii_case(&to);
                            if ready || std::time::Instant::now() >= deadline {
                                break;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        }
                    }
                    let j: String = proxy.call("SmsSend", &(to.as_str(), text.join(" ").as_str())).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if v["ok"].as_bool().unwrap_or(false) {
                        println!("sent to {}", v["to"].as_str().unwrap_or("?"));
                    } else {
                        println!("{}", v["error"].as_str().unwrap_or("failed"));
                        std::process::exit(1);
                    }
                }
                other => {
                    println!("unknown: sms {other}");
                    println!("sms | sms read <id|name> | sms send <id|name|number> <text>");
                    std::process::exit(2);
                }
            }
        }
        "doc" | "docs" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "list".into());
            let arg3 = std::env::args().nth(3).unwrap_or_default();
            let arg4 = std::env::args().nth(4).unwrap_or_default();
            match sub.as_str() {
                "list" => {
                    let j: String = proxy.call("ScanDocs", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let arr = v.as_array().cloned().unwrap_or_default();
                    if arr.is_empty() {
                        println!("no document drafts.");
                        println!("Scan pages from the phone and they collect here until you finish them.");
                    }
                    for d in arr {
                        println!(
                            "{}  {} page(s)  {}",
                            d["id"].as_str().unwrap_or("?"),
                            d["pages"].as_array().map(|a| a.len()).unwrap_or(0),
                            d["name"].as_str().unwrap_or("")
                        );
                    }
                }
                "show" => {
                    let j: String = proxy.call("ScanDocShow", &(arg3.as_str(),)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() {
                        println!("{e}");
                        std::process::exit(1);
                    }
                    println!("draft {}  {}", v["id"].as_str().unwrap_or("?"), v["name"].as_str().unwrap_or(""));
                    println!("dir  {}", v["dir"].as_str().unwrap_or("?"));
                    for p in v["pages"].as_array().cloned().unwrap_or_default() {
                        println!(
                            "  {}. {}  edges={:<9} rotate={:<3} mode={:<6} {}x{}{}{}",
                            p["n"], p["id"].as_str().unwrap_or("?"),
                            p["corners_source"].as_str().unwrap_or("?"),
                            p["rotate"].as_i64().unwrap_or(0),
                            p["mode"].as_str().unwrap_or("?"),
                            p["size"][0], p["size"][1],
                            p["text"]["words"].as_u64()
                                .map(|w| format!("  text={w}w@{:.0}", p["text"]["mean_confidence"].as_f64().unwrap_or(0.0)))
                                .unwrap_or_default(),
                            // Only ever printed when something is wrong, so the ordinary case stays one
                            // line a page.
                            match p["state"].as_str().unwrap_or("ok") {
                                "source-lost" => "  [source photo gone: export only]",
                                "lost" => "  [files gone]",
                                _ => "",
                            }
                        );
                    }
                    let removed = v["removed"].as_array().cloned().unwrap_or_default();
                    if !removed.is_empty() {
                        println!(
                            "{} removed page(s) still recoverable: {}",
                            removed.len(),
                            removed.iter().map(|p| p["id"].as_str().unwrap_or("?")).collect::<Vec<_>>().join(" ")
                        );
                    }
                    println!("{} recorded edit(s)", v["history"]);
                    println!("\npreviews are in the dir above; corners are in original-photo pixels");
                }
                "set" => {
                    // orbitctl doc set <doc> <page> [--corners "..."|auto|full] [--rotate N] [--mode M]
                    let args: Vec<String> = std::env::args().collect();
                    let mut corners = String::new();
                    let mut rotate: i32 = -1;
                    let mut mode = String::new();
                    let mut i = 5;
                    while i < args.len() {
                        match args[i].as_str() {
                            "--corners" | "-c" => { corners = args.get(i+1).cloned().unwrap_or_default(); i += 2; }
                            "--auto" => { corners = "auto".into(); i += 1; }
                            "--full" => { corners = "full".into(); i += 1; }
                            "--rotate" | "-r" => {
                                rotate = args.get(i+1).and_then(|v| v.parse().ok()).unwrap_or(-1); i += 2;
                            }
                            "--mode" | "-m" => { mode = args.get(i+1).cloned().unwrap_or_default(); i += 2; }
                            other => { println!("unknown option {other}"); std::process::exit(2); }
                        }
                    }
                    let j: String = proxy.call(
                        "ScanDocSet",
                        &(arg3.as_str(), arg4.as_str(), corners.as_str(), rotate, mode.as_str()),
                    ).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    println!(
                        "page {}: edges={} rotate={} mode={} -> {}x{}",
                        v["page"].as_str().unwrap_or("?"),
                        v["corners_source"].as_str().unwrap_or("?"),
                        v["rotate"], v["mode"].as_str().unwrap_or("?"),
                        v["size"][0], v["size"][1]
                    );
                }
                "order" => {
                    let j: String = proxy.call("ScanDocOrder", &(arg3.as_str(), arg4.as_str())).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    println!("order is now {}", v["order"]);
                }
                "remove" | "rm" => {
                    let j: String = proxy.call("ScanDocRemove", &(arg3.as_str(), arg4.as_str())).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    println!("removed {}; {} page(s) left", v["removed"].as_str().unwrap_or("?"), v["pages"]);
                }
                "finish" | "finalise" | "finalize" => {
                    let ocr = std::env::args().any(|a| a == "--ocr");
                    let name = if arg4.starts_with("--") { String::new() } else { arg4.clone() };
                    let j: String = proxy.call(
                        "ScanDocFinalise", &(arg3.as_str(), name.as_str(), ocr)
                    ).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    println!(
                        "{} page(s) -> {} ({} KB){}",
                        v["pages"], v["out"].as_str().unwrap_or("?"),
                        v["bytes"].as_u64().unwrap_or(0) / 1024,
                        if v["text_layer"].as_bool().unwrap_or(false) { ", searchable" } else { "" }
                    );
                    for p in v["page_detail"].as_array().cloned().unwrap_or_default() {
                        if let Some(why) = p["text_layer_skipped"].as_str() {
                            println!("  page {}: {}", p["n"], why);
                        }
                    }
                }
                "discard" => {
                    let j: String = proxy.call("ScanDocDiscard", &(arg3.as_str(),)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    println!("discarded {}", v["discarded"].as_str().unwrap_or("?"));
                }
                "restore" => {
                    let j: String = proxy.call("ScanDocRestore", &(arg3.as_str(), arg4.as_str())).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    println!(
                        "restored {} at position {}; {} page(s)",
                        v["restored"].as_str().unwrap_or("?"), v["at"].as_i64().unwrap_or(0) + 1, v["pages"]
                    );
                }
                "history" | "log" => {
                    let j: String = proxy.call("ScanDocHistory", &(arg3.as_str(),)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    let entries = v["entries"].as_array().cloned().unwrap_or_default();
                    if entries.is_empty() {
                        println!("no recorded edits.");
                        println!("Drafts that predate the edit history have none; the next edit starts one.");
                    }
                    for e in &entries {
                        // Undone entries are struck through with a marker rather than hidden: the point
                        // of an append-only history is that nothing disappears from it.
                        println!(
                            "{:>4}  {:<7} {:<6} {}{}",
                            e["seq"].as_u64().unwrap_or(0),
                            e["op"].as_str().unwrap_or("?"),
                            e["by"].as_str().unwrap_or("?"),
                            e["summary"].as_str().unwrap_or(""),
                            if e["undone"].as_bool().unwrap_or(false) { "   [undone]" }
                            else if e["undoes"].as_u64().is_some() { "   (an undo)" }
                            else if e["redoes"].as_u64().is_some() { "   (a redo)" }
                            else { "" }
                        );
                    }
                    let damaged = v["damaged_history_lines"].as_u64().unwrap_or(0);
                    if damaged > 0 {
                        println!(
                            "\n{damaged} history line(s) could not be read — almost certainly one \
                             record being written when the daemon was killed. Everything before it is intact."
                        );
                    }
                    println!(
                        "\nundo would reverse {}; redo would re-apply {}",
                        v["can_undo"].as_u64().map(|s| s.to_string()).unwrap_or_else(|| "nothing".into()),
                        v["can_redo"].as_u64().map(|s| s.to_string()).unwrap_or_else(|| "nothing".into())
                    );
                }
                "undo" | "redo" => {
                    let redo = sub == "redo";
                    let j: String = proxy.call("ScanDocUndo", &(arg3.as_str(), redo)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    println!(
                        "{} edit {}: {}",
                        if redo { "re-applied" } else { "reversed" },
                        v["target"].as_u64().unwrap_or(0),
                        v["summary"].as_str().unwrap_or("")
                    );
                }
                "check" => {
                    let j: String = proxy.call("ScanDocCheck", &(arg3.as_str(),)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    for p in v["pages"].as_array().cloned().unwrap_or_default() {
                        println!(
                            "  {}. {}  {:<12} source={:<5} render={:<5} text={}",
                            p["n"], p["id"].as_str().unwrap_or("?"),
                            p["state"].as_str().unwrap_or("?"),
                            p["source_present"].as_bool().unwrap_or(false),
                            p["render_present"].as_bool().unwrap_or(false),
                            p["recognised"].as_bool().unwrap_or(false)
                        );
                    }
                    println!(
                        "{} edit(s) recorded, {} undone, {} removed page(s) recoverable",
                        v["history"], v["undone"], v["removed_pages"]
                    );
                    if v["broken_pages"].as_u64().unwrap_or(0) > 0 {
                        println!(
                            "{} page(s) have lost a file. A page with a render but no source photo can \
                             still be exported, but its crop and rotation can no longer be changed \
                             — every re-render starts from the original.",
                            v["broken_pages"]
                        );
                    }
                    if v["damaged_history_lines"].as_u64().unwrap_or(0) > 0 {
                        println!("{} unreadable history line(s)", v["damaged_history_lines"]);
                    }
                    if v["history_gap"].as_bool().unwrap_or(false) {
                        println!(
                            "the index is newer than the last recorded edit: something changed this \
                             document without going through the daemon, so undo may put back a state \
                             that was already replaced"
                        );
                    }
                    let un = v["unreferenced_files"].as_u64().unwrap_or(0);
                    if un > 0 {
                        println!(
                            "{un} file(s) ({} KB) no page refers to — removed pages keep theirs on purpose",
                            v["unreferenced_bytes"].as_u64().unwrap_or(0) / 1024
                        );
                    }
                    println!("{}", if v["healthy"].as_bool().unwrap_or(false) { "healthy" } else { "see above" });
                }
                "ocr" => {
                    let force = std::env::args().any(|a| a == "--force");
                    let page = if arg4.starts_with("--") { String::new() } else { arg4.clone() };
                    let j: String = proxy.call("ScanDocOcr", &(arg3.as_str(), page.as_str(), force)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    for p in v["pages"].as_array().cloned().unwrap_or_default() {
                        if let Some(e) = p["error"].as_str() {
                            println!("  {}: {e}", p["page"].as_str().unwrap_or("?"));
                            continue;
                        }
                        println!(
                            "  {}: {} words, mean confidence {}{}{}",
                            p["page"].as_str().unwrap_or("?"), p["words"],
                            p["mean_confidence"].as_f64().map(|c| format!("{c:.0}"))
                                .unwrap_or_else(|| "none".into()),
                            if p["cached"].as_bool().unwrap_or(false) { " (already done; --force to redo)" } else { "" },
                            // Said every time, because a low score is not a failure to fix but a fact
                            // about the page: 37 on handwriting against 96 on print, measured. A page
                            // with no words at all is a different statement and gets its own — "below
                            // the floor" reads as if something was read badly, not as nothing at all.
                            if p["words"].as_u64() == Some(0) { " — nothing was read on this page" }
                            else if p["trustworthy"].as_bool().unwrap_or(true) { "" }
                            else { " — below the floor, so this text is a guess and gets no PDF text layer" }
                        );
                    }
                }
                "text" => {
                    let page = if arg4.starts_with("--") { String::new() } else { arg4.clone() };
                    let boxes = std::env::args().any(|a| a == "--boxes");
                    let j: String = proxy.call("ScanDocText", &(arg3.as_str(), page.as_str())).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    for p in v["pages"].as_array().cloned().unwrap_or_default() {
                        println!(
                            "--- page {} {} --- {} word(s), mean confidence {}, {} correction(s){}",
                            p["n"], p["page"].as_str().unwrap_or("?"),
                            p["words"].as_array().map(|a| a.len()).unwrap_or(0),
                            p["mean_confidence"].as_f64().map(|c| format!("{c:.0}"))
                                .unwrap_or_else(|| "none".into()),
                            p["corrections"].as_u64().unwrap_or(0),
                            if p["positions_stale"].as_bool().unwrap_or(false) {
                                "  [positions are from an older render]"
                            } else { "" }
                        );
                        if boxes {
                            for w in p["words"].as_array().cloned().unwrap_or_default() {
                                println!(
                                    "  {:>4} {:>5.0}%  {:<20} x={} y={} w={} h={}{}",
                                    w["i"].as_u64().unwrap_or(0), w["conf"].as_f64().unwrap_or(0.0),
                                    w["text"].as_str().unwrap_or(""),
                                    w["box"][0], w["box"][1], w["box"][2], w["box"][3],
                                    w["was"].as_str().map(|o| format!("  (was {o:?})")).unwrap_or_default()
                                );
                            }
                        } else {
                            println!("{}", p["text"].as_str().unwrap_or(""));
                        }
                        for st in p["stale_corrections"].as_array().cloned().unwrap_or_default() {
                            println!(
                                "  correction {} not applied: expected {:?} at word {}, found {:?}",
                                st["seq"], st["expected"].as_str().unwrap_or(""), st["word"],
                                st["found"].as_str().unwrap_or("<nothing>")
                            );
                        }
                    }
                }
                "fix" => {
                    // orbitctl doc fix <id> <page> <word#> <text...>
                    let args: Vec<String> = std::env::args().collect();
                    let word: u32 = args.get(5).and_then(|v| v.parse().ok()).unwrap_or(u32::MAX);
                    let text = args[6..].join(" ");
                    if word == u32::MAX || text.trim().is_empty() {
                        println!("doc fix <id> <page> <word#> <text>");
                        println!("word numbers come from `orbitctl doc text <id> <page> --boxes`");
                        std::process::exit(2);
                    }
                    let j: String = proxy.call(
                        "ScanDocFixText", &(arg3.as_str(), arg4.as_str(), word, text.as_str())
                    ).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    println!(
                        "page {} word {}: {:?} -> {:?}  (edit {})",
                        v["page"].as_str().unwrap_or("?"), v["word"],
                        v["was"].as_str().unwrap_or(""), v["text"].as_str().unwrap_or(""),
                        v["seq"]
                    );
                }
                "export" => {
                    let format = if arg4.is_empty() { "text".to_string() } else { arg4.clone() };
                    let j: String = proxy.call("ScanDocExport", &(arg3.as_str(), format.as_str())).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if let Some(e) = v["error"].as_str() { println!("{e}"); std::process::exit(1); }
                    println!(
                        "{} page(s) -> {} ({} bytes)",
                        v["pages"], v["out"].as_str().unwrap_or("?"), v["bytes"]
                    );
                }
                other => {
                    println!("unknown: doc {other}");
                    println!("doc list | show <id> | set <id> <page> [...] | order <id> <list>");
                    println!("doc remove <id> <page> | restore <id> <page> | discard <id>");
                    println!("doc ocr <id> [page] [--force] | text <id> [page] [--boxes]");
                    println!("doc fix <id> <page> <word#> <text> | history <id> | undo <id> | redo <id>");
                    println!("doc check <id> | export <id> [text|json] | finish <id> [name] [--ocr]");
                    std::process::exit(2);
                }
            }
        }
        "copy-image" | "send-image" => {
            let device = std::env::args().nth(2).unwrap_or_default();
            let j: String = proxy.call("ClipboardSendImage", &(device.as_str(),)).await?;
            let v: serde_json::Value = serde_json::from_str(&j)?;
            if v["ok"].as_bool().unwrap_or(false) {
                println!(
                    "sent the clipboard image to the phone ({}, transfer {})",
                    v["mime"].as_str().unwrap_or("?"),
                    v["id"].as_str().unwrap_or("?")
                );
            } else {
                println!("{}", v["error"].as_str().unwrap_or("failed"));
                std::process::exit(1);
            }
        }
        "copy" => {
            let text = std::env::args().skip(2).collect::<Vec<_>>().join(" ");
            let ok: bool = proxy.call("ClipboardPush", &text.as_str()).await?;
            println!("{}", if ok { "stored and forwarded" } else { "not stored (duplicate, too large, or filtered as sensitive)" });
        }
        "streams" => {
            let json: String = proxy.call("Streams", &()).await?;
            let v: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap_or_default();
            if v.is_empty() {
                println!("no streams.");
                println!("A phone opens one by connecting to the bulk plane; see docs/PROTOCOL.md.");
            }
            for s in &v {
                // Pipeline health is reported separately from the connection on purpose: a
                // live socket with a dead gst-launch looks identical from the network side.
                let running =
                    if s["pipeline_running"].as_bool().unwrap_or(false) { "running" } else { "DEAD" };
                let kib = s["bytes"].as_u64().unwrap_or(0) / 1024;
                match s["sample_rate"].as_u64() {
                    // Audio, which has no geometry. Printing `0x0@0` for it would look like a
                    // failed negotiation rather than a category that does not have one.
                    Some(rate) => {
                        let ch = s["channels"].as_u64().unwrap_or(0);
                        let rms = s["rms"].as_f64().unwrap_or(0.0);
                        let peak = s["peak"].as_f64().unwrap_or(0.0);
                        println!(
                            "{:<10} {} Hz x{}  {} KiB  rms={:.4} peak={:.4}  pipeline={}",
                            s["kind"].as_str().unwrap_or("?"),
                            rate, ch, kib, rms, peak, running,
                        );
                        // The line that makes an audio stream debuggable at all. Bytes flowing with
                        // every frame silent is the *normal* symptom of an app that opted out of
                        // playback capture, or of a phone call — which Android excludes from
                        // capture outright — and it is indistinguishable from a healthy stream by
                        // byte count alone.
                        let frames = s["audio_frames"].as_u64().unwrap_or(0);
                        let silent = s["silent_frames"].as_u64().unwrap_or(0);
                        if frames > 0 {
                            let pct = 100.0 * silent as f64 / frames as f64;
                            println!("    {silent}/{frames} frames were digital silence ({pct:.0}%)");
                            // The same symptom means opposite things in the two directions, and
                            // saying the wrong one sends the reader looking at the wrong machine.
                            if silent == frames {
                                match s["kind"].as_str() {
                                    Some("audio-out") => println!(
                                        "    This laptop has played nothing since the stream \
                                         started. That is not a fault: silence is measured and then \
                                         not sent, so the phone is idle on purpose. Play something \
                                         and the RMS moves within half a second."
                                    ),
                                    _ => println!(
                                        "    Nothing audible has arrived. The link is fine — the \
                                         phone is not playing anything Orbit is allowed to capture. \
                                         Phone CALLS can never be captured, and some apps opt out."
                                    ),
                                }
                            }
                        }
                        // For `audio-out`, everything above describes what left this laptop, and
                        // that is exactly the trap the webcam stall taught: a healthy byte counter
                        // and a live child process said "working" for weeks while nothing came out
                        // the far end. So the far end is asked. This is the phone's own count of
                        // what it handed to its mixer, and its own measurement of how far behind it
                        // is — one extra D-Bus call, made only when this stream is up.
                        if s["kind"].as_str() == Some("audio-out") {
                            let j: String =
                                proxy.call("AudioOutStatus", &()).await.unwrap_or_default();
                            let a: serde_json::Value =
                                serde_json::from_str(&j).unwrap_or_default();
                            match a["phone_report"].as_object() {
                                Some(r) => println!(
                                    "    the phone confirms {} frames played, {} dropped, {:.0} ms \
                                     behind (reported {}s ago)",
                                    r.get("frames_played").and_then(|x| x.as_u64()).unwrap_or(0),
                                    r.get("frames_dropped").and_then(|x| x.as_u64()).unwrap_or(0),
                                    r.get("delay_ms").and_then(|x| x.as_f64()).unwrap_or(0.0),
                                    r.get("age_secs").and_then(|x| x.as_u64()).unwrap_or(0),
                                ),
                                None => println!(
                                    "    the phone has not confirmed playing anything yet. It \
                                     reports every 10s while audio flows and not at all while this \
                                     laptop is silent, so this is only a fault if the RMS above is \
                                     moving."
                                ),
                            }
                        }
                    }
                    None => {
                        // The byte count is labelled with which side of the pipeline it was taken
                        // on. `in` means the pipeline accepted it; nothing here claims it came out.
                        let side =
                            if s["bytes_are_output"].as_bool().unwrap_or(false) { "out" } else { "in" };
                        println!(
                            "{:<10} {}x{}@{}  {} KiB {side}  pipeline={}",
                            s["kind"].as_str().unwrap_or("?"),
                            s["width"].as_u64().unwrap_or(0),
                            s["height"].as_u64().unwrap_or(0),
                            s["fps"].as_u64().unwrap_or(0),
                            kib, running,
                        );
                        // The sentence the daemon composed, which is the one place that knows what
                        // is *not* measured. Printing the numbers without it is how the virtual
                        // camera read as healthy for weeks: every individual figure was true.
                        if let Some(h) = s["health"].as_str() {
                            println!("    {h}");
                        }
                        // And the check that would actually settle it, named rather than implied.
                        // A reader who has just been told the output is unmeasured needs to know
                        // what to run next; §3.2's rule about naming the reason applies to a
                        // missing measurement too.
                        if s["kind"].as_str() == Some("webcam")
                            && !s["bytes_are_output"].as_bool().unwrap_or(false)
                        {
                            println!(
                                "    To verify: grab two frames a second apart and compare them.\n                                 \x20     ffmpeg -f v4l2 -i /dev/video9 -frames:v 1 -y a.png \\\n                                 \x20       && sleep 1 && ffmpeg -f v4l2 -i /dev/video9 -frames:v 1 -y b.png \\\n                                 \x20       && md5sum a.png b.png\n                                 \x20   Identical hashes with the count above still climbing is the \
                                 stall this line exists to catch."
                            );
                        }
                    }
                }
                if let Some(e) = s["last_error"].as_str() {
                    println!("    {e}");
                }
            }
        }
        // ── the phone as a speaker for this laptop ───────────────────────────
        //
        // Named after the stream it starts rather than after the intention ("speaker", "headset"),
        // because the two things a person does when it misbehaves are `orbitctl streams` and
        // `orbitctl stop-stream audio-out`, and both print that word.
        "audio-out" | "speaker" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match sub.as_str() {
                "on" | "start" => {
                    let msg: String = proxy.call("AudioOutStart", &()).await?;
                    println!("{msg}");
                    // Said here rather than left to be discovered: the request is asynchronous, so
                    // the useful next command is not obvious from a message that says "asked".
                    println!(
                        "the phone dials back to open the stream; `orbitctl streams` shows it, \
                         with the RMS of what is being sent."
                    );
                }
                "off" | "stop" => {
                    let stopped: bool = proxy.call("AudioOutStop", &()).await?;
                    println!(
                        "{}",
                        match stopped {
                            true => "stopped: capture ended here and the phone was told",
                            // Not an error. Telling the phone anyway is the point of this path —
                            // it is how a phone that is playing a stream this daemon has forgotten
                            // (after a restart, say) is made to stop.
                            false => "nothing was capturing here; the phone was told to stop anyway",
                        }
                    );
                }
                "status" | "" => {
                    let j: String = proxy.call("AudioOutStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("requested : {}", v["requested"].as_bool().unwrap_or(false));
                    println!("streaming : {}", v["streaming"].as_bool().unwrap_or(false));
                    println!("format    : {}", v["format"].as_str().unwrap_or("?"));
                    match v["phone_said"].as_str() {
                        Some(w) => println!("phone said: {w}"),
                        // Meaningful rather than missing: the phone answers every start, so silence
                        // means the message never got there or the app is not running.
                        None => println!("phone said: nothing yet"),
                    }
                    println!("starts    : {}", v["starts"].as_u64().unwrap_or(0));
                    println!("refusals  : {}", v["refusals"].as_u64().unwrap_or(0));
                    // The line that says the audio reached a speaker rather than a socket. Bytes
                    // leaving this laptop prove nothing about the far end: the phone counts what it
                    // handed to its own mixer and measures how far behind it is, and this is that
                    // number coming back.
                    match v["phone_report"].as_object() {
                        Some(r) => {
                            println!(
                                "phone plays: {} frames, {} dropped, {:.0} ms behind, reported {}s ago",
                                r.get("frames_played").and_then(|x| x.as_u64()).unwrap_or(0),
                                r.get("frames_dropped").and_then(|x| x.as_u64()).unwrap_or(0),
                                r.get("delay_ms").and_then(|x| x.as_f64()).unwrap_or(0.0),
                                r.get("age_secs").and_then(|x| x.as_u64()).unwrap_or(0),
                            );
                        }
                        None => println!(
                            "phone plays: nothing reported yet — the phone reports every 10s while \
                             audio is flowing, and not at all while the laptop is silent"
                        ),
                    }
                    println!("\n{}", v["silence"].as_str().unwrap_or(""));
                    println!("{}", v["exclusive_with"].as_str().unwrap_or(""));
                }
                other => {
                    println!("unknown: audio-out {other}");
                    println!("usage: orbitctl audio-out status | on | off");
                    std::process::exit(2);
                }
            }
        }
        "stop-stream" => {
            let kind = std::env::args().nth(2).unwrap_or_default();
            let ok: bool = proxy.call("StopStream", &kind.as_str()).await?;
            println!("{}", if ok { "stopped" } else { "no such stream running" });
        }
        "input" => {
            let arg = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match arg.as_str() {
                "status" => {
                    let j: String = proxy.call("InputStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("{}", serde_json::to_string_pretty(&v)?);
                }
                "on" => {
                    // Empty mode = relative only, which needs no virtual monitor. Absolute
                    // positioning is opt-in via `input on virtual` or `input on eDP-1`.
                    let mode = std::env::args().nth(3).unwrap_or_default();
                    let ok: bool = proxy.call("InputEnable", &(true, mode.as_str())).await?;
                    println!("{}", if ok { "virtual input ENABLED — a paired device can now control this desktop" } else { "failed" });
                }
                "off" => {
                    let _: bool = proxy.call("InputEnable", &(false, "")).await?;
                    println!("virtual input disabled");
                }
                "type" => {
                    let text = std::env::args().skip(3).collect::<Vec<_>>().join(" ");
                    let n: u32 = proxy.call("InputType", &text.as_str()).await?;
                    println!("typed {n} character(s)");
                }
                "move" => {
                    let dx: f64 = std::env::args().nth(3).and_then(|v| v.parse().ok()).unwrap_or(0.0);
                    let dy: f64 = std::env::args().nth(4).and_then(|v| v.parse().ok()).unwrap_or(0.0);
                    let ok: bool = proxy.call("InputPointer", &("relative", dx, dy)).await?;
                    println!("{}", if ok { "moved" } else { "failed" });
                }
                "to" => {
                    let x: f64 = std::env::args().nth(3).and_then(|v| v.parse().ok()).unwrap_or(0.0);
                    let y: f64 = std::env::args().nth(4).and_then(|v| v.parse().ok()).unwrap_or(0.0);
                    let ok: bool = proxy.call("InputPointer", &("absolute", x, y)).await?;
                    println!("{}", if ok { "moved" } else { "failed" });
                }
                "click" => {
                    // 0x110 is BTN_LEFT.
                    let _: bool = proxy.call("InputButton", &(0x110i32, true)).await?;
                    let _: bool = proxy.call("InputButton", &(0x110i32, false)).await?;
                    println!("clicked");
                }
                "scroll" => {
                    let steps: i32 = std::env::args().nth(3).and_then(|v| v.parse().ok()).unwrap_or(1);
                    let ok: bool = proxy.call("InputScroll", &(0u32, steps)).await?;
                    println!("{}", if ok { "scrolled" } else { "failed" });
                }
                other => {
                    eprintln!("usage: orbitctl input <status|on [mode]|off|type <text>|move <dx> <dy>|to <x> <y>|click|scroll [steps]>");
                    eprintln!("  unknown subcommand: {other}");
                    std::process::exit(2);
                }
            }
        }
        "desktop-notifications" | "dn" => {
            let arg = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match arg.as_str() {
                "on" | "off" => {
                    let on = arg == "on";
                    let _: bool = proxy.call("SetDesktopNotifications", &on).await?;
                    println!("desktop notifications {}", if on { "on" } else { "off" });
                }
                _ => {
                    let j: String = proxy.call("DesktopNotifications", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("{}", serde_json::to_string_pretty(&v)?);
                }
            }
        }
        "otp" => {
            let arg = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match arg.as_str() {
                "take" | "get" => {
                    let j: String = proxy.call("OtpTake", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    match v["code"].as_str() {
                        Some(c) => {
                            println!("{c}");
                            eprintln!("  from {} — {}",
                                v["app"].as_str().unwrap_or("?"),
                                v["context"].as_str().unwrap_or(""));
                            eprintln!("  (forgotten now; codes are single-use here)");
                        }
                        None => eprintln!("{}", v["error"].as_str().unwrap_or("no code")),
                    }
                }
                "clear" => {
                    let _: bool = proxy.call("OtpClear", &()).await?;
                    println!("cleared");
                }
                _ => {
                    let j: String = proxy.call("OtpStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("{}", serde_json::to_string_pretty(&v)?);
                }
            }
        }
        // ── the ESP8266 that runs the house ─────────────────────────────────
        //
        // Deliberately explicit about absolute versus toggle. The device used to offer only a toggle, so
        // "on" was not a thing you could ask for; with the Arduino's return line wired and v1.5 flashed it
        // is, and conflating the two would throw that away. `relay N on` is idempotent and self-corrects
        // after someone uses the wall switch; `relay N flip` is the old behaviour, kept for when a flip is
        // genuinely what you want.
        // ── the screen-capture guard ─────────────────────────────────────────
        //
        // Two passphrases exist and they are not interchangeable: this one protects *this laptop's* screen,
        // and the phone holds its own protecting the phone's. The device being captured is the one that
        // gets to say yes, which is what keeps the guarantee when the *other* end is compromised.
        // ── mirroring, either direction ──────────────────────────────────────
        //
        // Two passphrases, and they are not interchangeable. `mirror phone` proves the *phone's*
        // passphrase, because the phone guards its own screen; the phone proves this laptop's when it
        // asks the other way. Whichever screen is being captured is the end that decides.
        // ── proximity lock ──────────────────────────────────────────────────
        //
        // Off by default and deliberately so: every other feature here fails softly, and this one fails by
        // locking a machine somebody is using. The grace period is the setting that matters — the phone's
        // service is killed and restarted routinely, and treating that as "left the room" would lock the
        // laptop while its owner sits in front of it.
        // Named after what it does to *this laptop*, not after Bluetooth: the useful mental model is
        // "the phone's sound comes out of here", and the word Bluetooth is the mechanism.
        // Named `wake` rather than folded into `voice`, because "is the microphone open" is a
        // different question from "listen now" and somebody checking the first should not have to read
        // past the second.
        // A dry run, so a phrase can be checked without switching anything on.
        // A live trace of the whole voice pipeline, for the question "what did it actually hear?".
        //
        // Reads the journal rather than adding a second reporting channel to the daemon. Everything
        // below is already logged — this only has to find it and lay it out, and a D-Bus signal stream
        // would be a new interface to keep in step for no extra information.
        // Named `send-tab` rather than folded into `link send`, because it takes no argument — the
        // whole point is that it already knows which page you are looking at.
        "send-tab" | "sendtab" => {
            match proxy.call::<_, _, String>("SendTab", &()).await {
                Ok(j) => {
                    let v: serde_json::Value = serde_json::from_str(&j).unwrap_or_default();
                    println!("sent to the phone: {}", v["url"].as_str().unwrap_or("?"));
                    if let Some(t) = v["title"].as_str() {
                        println!("  {t}");
                    }
                }
                Err(e) => {
                    println!("{}", dbus_reason(&e));
                    std::process::exit(1);
                }
            }
        }

        "trace" | "voice-trace" => {
            use tokio::io::AsyncBufReadExt;
            println!("watching the voice pipeline — say the wake word. Ctrl-C to stop.\n");
            let mut child = tokio::process::Command::new("journalctl")
                .args([
                    "--user", "-u", "orbit-daemon", "-f", "-o", "cat", "--since", "now",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("cannot run journalctl: {e}"))?;
            let out = child.stdout.take().ok_or("no stdout from journalctl")?;
            let mut lines = tokio::io::BufReader::new(out).lines();

            // The journal carries tracing's ANSI colouring; strip it before matching, or every field
            // name arrives wrapped in escape codes.
            fn plain(s: &str) -> String {
                let mut out = String::with_capacity(s.len());
                let mut in_esc = false;
                for c in s.chars() {
                    if in_esc {
                        if c == 'm' {
                            in_esc = false;
                        }
                    } else if c == '\x1b' {
                        in_esc = true;
                    } else {
                        out.push(c);
                    }
                }
                out
            }
            // The parser lives at module scope so it can be tested; see `trace_field`.
            while let Ok(Some(raw)) = lines.next_line().await {
                let l = plain(&raw);
                if l.contains("wake word heard") {
                    println!(
                        "\n\x1b[1;36m● WAKE\x1b[0m      {} (score {})",
                        trace_field(&l, "word").unwrap_or_default(),
                        trace_field(&l, "score").unwrap_or_default()
                    );
                } else if l.contains("command capture finished") {
                    println!(
                        "  \x1b[36mrecorded\x1b[0m   {}s — {}",
                        trace_field(&l, "secs").unwrap_or_default(),
                        trace_field(&l, "reason").unwrap_or_default()
                    );
                } else if l.contains("captured a command") {
                    println!("  \x1b[36mlevelled\x1b[0m   gain {}", trace_field(&l, "gain").unwrap_or_default());
                } else if l.contains("transcribed") {
                    println!(
                        "  \x1b[1;33mheard\x1b[0m      \"{}\"   \x1b[2m[{} {}ms]\x1b[0m",
                        trace_field(&l, "heard").unwrap_or_default(),
                        trace_field(&l, "engine").unwrap_or_default(),
                        trace_field(&l, "ms").unwrap_or_default()
                    );
                } else if l.contains("understood a natural sentence") {
                    println!(
                        "  \x1b[35munderstood\x1b[0m {}   \x1b[2m[local model {}ms]\x1b[0m",
                        trace_field(&l, "intent").unwrap_or_default(),
                        trace_field(&l, "ms").unwrap_or_default()
                    );
                } else if l.contains("the model found no matching command") {
                    println!("  \x1b[35munderstood\x1b[0m nothing that matches a command");
                } else if l.contains("voice command applied") {
                    println!("  \x1b[1;32m✓ DID\x1b[0m      {}", trace_field(&l, "intent").unwrap_or_default());
                } else if l.contains("voice command failed") {
                    println!("  \x1b[1;31m✗ FAILED\x1b[0m   {}", l.split("failed: ").nth(1).unwrap_or(""));
                } else if l.contains("voice command not acted on:") {
                    println!(
                        "  \x1b[1;31m✗ REFUSED\x1b[0m  {}",
                        l.split("not acted on: ").nth(1).unwrap_or("").split(" heard=").next().unwrap_or("")
                    );
                } else if l.contains("datagrams lost") {
                    println!("  \x1b[33m! audio\x1b[0m    {} datagrams lost", trace_field(&l, "lost").unwrap_or_default());
                } else if l.contains("digital silence") {
                    println!("  \x1b[1;31m! mic\x1b[0m      delivering silence — is it muted?");
                }
            }
            let _ = child.kill().await;
        }


        "match" | "would" => {
            let text: Vec<String> = std::env::args().skip(2).collect();
            if text.is_empty() {
                println!("orbitctl match \"turn on the night light\"");
                std::process::exit(2);
            }
            let j: String = proxy.call("VoiceMatch", &(text.join(" ").as_str(),)).await?;
            let v: serde_json::Value = serde_json::from_str(&j).unwrap_or_default();
            if v["would_act"].as_bool() == Some(true) {
                println!(
                    "  would run: {}  ({:.0}%{})",
                    v["intent"].as_str().unwrap_or("?"),
                    v["score"].as_f64().unwrap_or(0.0) * 100.0,
                    v["number"].as_i64().map(|n| format!(", number {n}")).unwrap_or_default()
                );
            } else {
                println!("  would NOT run: {}", v["reason"].as_str().unwrap_or("?"));
            }
        }

        "wake" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            let show = |j: &str| {
                let v: serde_json::Value = serde_json::from_str(j).unwrap_or_default();
                println!(
                    "wake word  : {}",
                    v["words"].as_array().map(|a| a.iter()
                        .filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "))
                        .unwrap_or_default()
                );
                println!(
                    "state      : {}",
                    match (v["enabled"].as_bool(), v["muted"].as_bool(), v["listening"].as_bool()) {
                        (Some(true), Some(true), _) => "on, but MUTED",
                        (Some(true), _, Some(true)) => "listening",
                        (Some(true), _, _) => "on, not listening yet",
                        _ => "off",
                    }
                );
                println!("detections : {}", v["detections"].as_u64().unwrap_or(0));
                if let Some(w) = v["last_word"].as_str() {
                    println!("last heard : {w}");
                }
                println!(
                    "thresholds : wake {} · speech (VAD) {}",
                    v["threshold"].as_f64().unwrap_or(0.0),
                    v["vad"].as_f64().unwrap_or(0.0)
                );
                // §3.2 again: the actionable half.
                if let Some(r) = v["reason"].as_str() {
                    println!("\n{r}");
                }
            };
            match sub.as_str() {
                "on" | "enable" => {
                    let j: String = proxy.call("WakeEnable", &(true,)).await?;
                    show(&j);
                    println!(
                        "\nThe microphone is now read continuously. Nothing is transcribed, stored or \
                         sent until the wake word fires, and the strip glows while a capture is live. \
                         `orbitctl wake mute` stops reading it at all."
                    );
                }
                "off" | "disable" => {
                    let j: String = proxy.call("WakeEnable", &(false,)).await?;
                    show(&j);
                }
                "mute" => {
                    let j: String = proxy.call("WakeMute", &(true,)).await?;
                    show(&j);
                }
                "unmute" => {
                    let j: String = proxy.call("WakeMute", &(false,)).await?;
                    show(&j);
                }
                "words" => {
                    let words: Vec<String> = std::env::args().skip(3).collect();
                    if words.is_empty() {
                        println!("orbitctl wake words <name> [name...]");
                        println!(
                            "Prebuilt: hey_jarvis, alexa, hey_marvin, hey_mycroft, timer, weather.\n\
                             \"hey_orbit\" is not prebuilt — it needs a training run; an absolute path \
                             to a trained .onnx also works."
                        );
                        std::process::exit(2);
                    }
                    let j: String = proxy.call("WakeWords", &(words,)).await?;
                    show(&j);
                }
                _ => {
                    let j: String = proxy.call("WakeStatus", &()).await?;
                    show(&j);
                    println!(
                        "\norbitctl wake on | off | mute | unmute | words <name...>\n\
                         The wake word runs on this laptop, not on the node — its core cannot carry a \
                         model as well as the LEDs. Media is ignored by voice-activity detection rather \
                         than by loudness, so a film does not hold the microphone open."
                    );
                }
            }
        }

        "btaudio" | "handsfree" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match sub.as_str() {
                "on" | "connect" => {
                    match proxy.call::<_, _, String>("BtAudioConnect", &(true,)).await {
                        Ok(m) => println!("{m}"),
                        Err(e) => {
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }
                "off" | "disconnect" => {
                    match proxy.call::<_, _, String>("BtAudioConnect", &(false,)).await {
                        Ok(m) => println!("{m}"),
                        Err(e) => {
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }
                _ => {
                    let j: String = proxy.call("BtAudio", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j).unwrap_or_default();
                    println!(
                        "phone    : {}",
                        v["name"].as_str().unwrap_or("none paired as a hands-free gateway")
                    );
                    if let Some(a) = v["address"].as_str() {
                        println!("address  : {a}");
                    }
                    println!(
                        "link     : {}",
                        match (v["paired"].as_bool(), v["connected"].as_bool()) {
                            (Some(true), Some(true)) => "connected",
                            (Some(true), _) => "paired, not connected",
                            _ => "not paired",
                        }
                    );
                    // Both are reported because they are different capabilities and a phone can offer
                    // one without the other — call audio and media audio are separate profiles.
                    println!(
                        "carries  : {}{}",
                        if v["hands_free"].as_bool() == Some(true) { "call audio" } else { "" },
                        if v["media_audio"].as_bool() == Some(true) {
                            if v["hands_free"].as_bool() == Some(true) { " and media" } else { "media" }
                        } else {
                            ""
                        }
                    );
                    if let Some(c) = v["card"].as_str() {
                        println!("card     : {c}  profile={}", v["profile"].as_str().unwrap_or("?"));
                    }
                    // §3.2: a false is never left bare. This line is the actionable half.
                    if let Some(r) = v["reason"].as_str() {
                        println!("\n{r}");
                    }
                    println!(
                        "\norbitctl btaudio on | off   bring the link up or down\n\
                         This is the phone's own routing over Bluetooth, so call audio works too — \
                         which app-level capture cannot do, because Android forbids it."
                    );
                }
            }
        }

        "proximity" | "prox" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            let rest: Vec<String> = std::env::args().skip(3).collect();
            match sub.as_str() {
                "status" | "" => {
                    let j: String = proxy.call("ProximityStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("{}", serde_json::to_string_pretty(&v)?);
                }
                "on" => {
                    let grace: u32 = rest.first().and_then(|g| g.parse().ok()).unwrap_or(0);
                    let j: String = proxy.call("SetProximityLock", &(true, grace)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j).unwrap_or_default();
                    println!(
                        "proximity lock ON, grace {}s — the laptop locks when the phone stays away that long",
                        v["grace_secs"].as_u64().unwrap_or(grace as u64)
                    );
                    println!("it will not lock while something holds an idle inhibitor, and it locks once");
                    println!("per departure rather than repeatedly.");
                }
                "off" => {
                    let _: String = proxy.call("SetProximityLock", &(false, 0u32)).await?;
                    println!("proximity lock off");
                }
                other => {
                    println!("unknown: proximity {other}");
                    println!("usage: orbitctl proximity status | on [grace_secs] | off");
                    std::process::exit(2);
                }
            }
        }

        "mirror" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match sub.as_str() {
                "status" | "" => {
                    let j: String = proxy.call("MirrorStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let g = &v["guard"];
                    println!(
                        "this laptop's screen: passphrase {}, phone may start it {}",
                        if g["passphrase_set"].as_bool().unwrap_or(false) { "set" } else { "NOT set" },
                        if g["allow_remote"].as_bool().unwrap_or(false) { "YES" } else { "no" },
                    );
                    println!(
                        "the phone's passphrase is {} here",
                        if v["phone_passphrase_known"].as_bool().unwrap_or(false) {
                            "remembered"
                        } else {
                            "not known"
                        }
                    );
                    println!(
                        "announcing: {}   granted {}   denied {}",
                        v["announcing"].as_bool().unwrap_or(false),
                        v["granted"].as_u64().unwrap_or(0),
                        v["denied"].as_u64().unwrap_or(0),
                    );
                    let s: String = proxy.call("Streams", &()).await.unwrap_or_default();
                    if let Ok(sv) = serde_json::from_str::<serde_json::Value>(&s) {
                        let n = sv.as_array().map(|a| a.len()).unwrap_or(0);
                        println!("live streams: {n}");
                    }
                }

                // Ask the phone to show its screen. Prompts for the phone's passphrase unless it is
                // already remembered from earlier in this daemon's run.
                "phone" => {
                    let known: bool = {
                        let j: String = proxy.call("MirrorStatus", &()).await?;
                        let v: serde_json::Value = serde_json::from_str(&j)?;
                        v["phone_passphrase_known"].as_bool().unwrap_or(false)
                    };
                    if !known {
                        let pass = ask_hidden("the PHONE's screen passphrase: ")?;
                        if pass.is_empty() {
                            println!("nothing entered");
                            std::process::exit(1);
                        }
                        let _: bool = proxy.call("MirrorRememberPhone", &(pass.as_str(),)).await?;
                    }
                    match proxy.call::<_, _, bool>("MirrorPhone", &()).await {
                        Ok(_) => {
                            println!("asked the phone. It will challenge, and a window opens if it agrees.");
                            println!("if nothing happens, `orbitctl mirror status` shows whether it denied.");
                        }
                        Err(e) => {
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }

                "forget" => {
                    let _: bool = proxy.call("MirrorForgetPhone", &()).await?;
                    println!("forgot the phone's passphrase");
                }

                "stop" => {
                    let n: u32 = proxy.call("MirrorStop", &()).await?;
                    println!("stopped; told {n} device(s)");
                }

                other => {
                    println!("unknown: mirror {other}");
                    println!("usage: orbitctl mirror status | phone | forget | stop");
                    println!("  the phone asks for THIS laptop's screen from its own app — see");
                    println!("  `orbitctl screen allow on` to permit that.");
                    std::process::exit(2);
                }
            }
        }

        "screen" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            let rest: Vec<String> = std::env::args().skip(3).collect();
            match sub.as_str() {
                "status" | "" => {
                    let j: String = proxy.call("ScreenGuardStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!(
                        "passphrase {}   remote capture {}   unlocked {}",
                        if v["passphrase_set"].as_bool().unwrap_or(false) { "set" } else { "NOT set" },
                        if v["allow_remote"].as_bool().unwrap_or(false) { "ALLOWED" } else { "off" },
                        if v["unlocked"].as_bool().unwrap_or(false) { "yes" } else { "no" },
                    );
                    let fails = v["failed_attempts"].as_u64().unwrap_or(0);
                    if fails > 0 {
                        println!("{fails} failed attempt(s) — further tries are being delayed");
                    }
                    println!("\nthis guards THIS laptop's screen. The phone guards its own.");
                    if !v["passphrase_set"].as_bool().unwrap_or(false) {
                        println!("set one with: orbitctl screen passphrase <new>");
                    } else if !v["allow_remote"].as_bool().unwrap_or(false) {
                        println!("the phone cannot start a capture of this screen until:");
                        println!("  orbitctl screen allow on");
                    }
                }
                "passphrase" | "passwd" => {
                    // Read from a prompt, never from argv: a passphrase on the command line lands in the
                    // shell history and in every `ps` listing on the machine.
                    let new = if rest.is_empty() {
                        ask_hidden("new passphrase: ")?
                    } else {
                        rest.join(" ")
                    };
                    let current = {
                        let j: String = proxy.call("ScreenGuardStatus", &()).await?;
                        let v: serde_json::Value = serde_json::from_str(&j)?;
                        if v["passphrase_set"].as_bool().unwrap_or(false) {
                            ask_hidden("current passphrase: ")?
                        } else {
                            String::new()
                        }
                    };
                    match proxy
                        .call::<_, _, bool>("ScreenSetPassphrase", &(current.as_str(), new.as_str()))
                        .await
                    {
                        Ok(_) => println!("passphrase set"),
                        Err(e) => {
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }
                "allow" => {
                    let on = matches!(rest.first().map(|s| s.as_str()), Some("on") | Some("yes"));
                    let off = matches!(rest.first().map(|s| s.as_str()), Some("off") | Some("no"));
                    if !on && !off {
                        println!("usage: orbitctl screen allow on|off");
                        std::process::exit(2);
                    }
                    let pass = ask_hidden("passphrase: ")?;
                    match proxy
                        .call::<_, _, bool>("ScreenAllowRemote", &(pass.as_str(), on))
                        .await
                    {
                        Ok(_) => println!(
                            "the phone {} start a capture of this laptop's screen",
                            if on { "may now" } else { "may no longer" }
                        ),
                        Err(e) => {
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }
                "unlock" => {
                    let pass = ask_hidden("passphrase: ")?;
                    match proxy.call::<_, _, bool>("ScreenUnlock", &(pass.as_str(),)).await {
                        Ok(_) => println!("unlocked — requests to capture the phone can now be answered"),
                        Err(e) => {
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }
                "lock" => {
                    let _: bool = proxy.call("ScreenLock", &()).await?;
                    println!("locked");
                }
                // Stealth: blank the monitor in the room, keep the capture alive.
                //
                // Here as well as on the phone because the failure this must not have is a monitor
                // left dark, and "the phone is what turns it back on" would be a bad place to be
                // standing if the phone is what has gone wrong.
                "stealth" => {
                    let arg = rest.first().map(|s| s.as_str()).unwrap_or("");
                    let hide = match arg {
                        "on" | "hide" => true,
                        "off" | "show" | "restore" => false,
                        _ => {
                            println!("usage: orbitctl screen stealth on|off");
                            std::process::exit(2);
                        }
                    };
                    match proxy.call::<_, _, bool>("ScreenStealth", &(hide,)).await {
                        Ok(hidden) => println!(
                            "{}",
                            if hidden {
                                "monitor blanked — the phone still sees the screen"
                            } else {
                                "monitor restored"
                            }
                        ),
                        Err(e) => {
                            println!("{}", dbus_reason(&e));
                            std::process::exit(1);
                        }
                    }
                }
                other => {
                    println!("unknown: screen {other}");
                    println!("usage: orbitctl screen status | passphrase | allow on|off | unlock | lock");
                    println!("       orbitctl screen stealth on|off   (blank the monitor, mute the room)");
                    println!("  the sound itself: orbitctl audio-out on|off");
                    std::process::exit(2);
                }
            }
        }

        // The LED strip and whatever is driving it.
        //
        // This subcommand did not exist, which was a documented defect rather than an omission: two
        // places already told the user to run it. `integration::hyperhdr::self_test` ends with "run
        // `orbitctl light clear`" and the orbitnode firmware README's bring-up checklist calls for
        // `orbitctl light status`, `orbitctl light effect rainbow` and `orbitctl light selftest`. Every
        // one of those instructions was unrunnable — the D-Bus methods behind them have existed since
        // Phase 4, so nothing was missing but the verb.
        "light" | "strip" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            let rest: Vec<String> = std::env::args().skip(3).collect();
            match sub.as_str() {
                "status" | "" => {
                    let j: String = proxy.call("LightStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("reachable : {}", v["reachable"].as_bool().unwrap_or(false));
                    println!("backend   : {}", v["backend"].as_str().unwrap_or("?"));
                    println!("host      : {}", v["wled"]["host"].as_str().unwrap_or("?"));
                    println!("leds      : {}", v["wled"]["leds"]);
                    println!("on        : {}", v["wled"]["on"]);
                    println!("brightness: {}", v["wled"]["brightness"]);
                    // `live` is the one field that answers "is something streaming at it", which is
                    // the question behind most reports of "the effect I chose does nothing".
                    println!("live      : {}", v["wled"]["live"]);
                    println!("frames    : {}", v["wled"]["frames_sent"]);
                    if let Some(r) = v["reason"].as_str() {
                        println!("\nreason: {r}");
                    }
                }
                // What is driving the strip, and everything that could. Prints `wanted` next to
                // `source` because the two differing is the whole diagnostic.
                "sources" => {
                    let j: String = proxy.call("LightSources", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("driving now  : {}", v["source"].as_str().unwrap_or("?"));
                    println!("asked for    : {}", v["wanted"].as_str().unwrap_or("?"));
                    println!("notify flash : {}", v["notify_flash"].as_bool().unwrap_or(false));
                    println!();
                    for e in v["sources"].as_array().cloned().unwrap_or_default() {
                        let id = e["id"].as_str().unwrap_or("?");
                        let mark = if Some(id) == v["source"].as_str() { "*" } else { " " };
                        if e["available"].as_bool().unwrap_or(false) {
                            println!("{mark} {id:16} {}", e["label"].as_str().unwrap_or(""));
                        } else {
                            println!(
                                "{mark} {id:16} {} — unavailable: {}",
                                e["label"].as_str().unwrap_or(""),
                                e["reason"].as_str().unwrap_or("no reason given")
                            );
                        }
                    }
                }
                "source" => {
                    let Some(id) = rest.first() else {
                        println!("usage: orbitctl light source <off|static|music-perimeter|music-edge|screen>");
                        println!("       orbitctl light sources   # what is available, and why not");
                        std::process::exit(2);
                    };
                    let now: String = proxy.call("LightSource", &(id.as_str(),)).await?;
                    println!("asked for: {id}");
                    println!("driving  : {now}");
                    if &now != id {
                        // Not an error: a source can be accepted and still not be what is driving the
                        // strip a moment later — a screen grab that started and a strip that stopped
                        // answering look identical from here. Saying so beats printing "ok".
                        println!(
                            "\nthese differ. `orbitctl light sources` says why, and \
                             `orbitctl ambient status` has the frame counter."
                        );
                    }
                }
                "notify-flash" | "flash-on-notify" => {
                    let want = rest.first().map(|s| s.as_str()).unwrap_or("");
                    let on = match want {
                        "on" | "true" | "1" => true,
                        "off" | "false" | "0" => false,
                        _ => {
                            println!("usage: orbitctl light notify-flash on|off");
                            std::process::exit(2);
                        }
                    };
                    let _: bool = proxy.call("LightNotifyFlash", &(on,)).await?;
                    println!("notification flashes: {}", if on { "on" } else { "off" });
                    if on {
                        println!(
                            "note: while the strip is being streamed to, the flash is composited \
                             into the ambient frames — without that it would be overwritten 50 ms \
                             later, because realtime UDP has no priority model."
                        );
                    }
                }
                // The keyboard light (#63). `-1` on any argument means "leave it alone", which is what
                // makes `keylight on` not have to know the brightness.
                "keylight" | "keyboard" | "kb" => {
                    let want = rest.first().map(|s| s.as_str()).unwrap_or("");
                    let (on, mut bri, mut warmth) = match want {
                        "" | "status" => (-1i32, -1i32, -1f64),
                        "on" | "true" | "1" => (1, -1, -1.0),
                        "off" | "false" | "0" => (0, -1, -1.0),
                        "bri" | "brightness" | "warmth" | "warm" => (-1, -1, -1.0),
                        other => {
                            println!("unknown: light keylight {other}");
                            println!(
                                "usage: orbitctl light keylight [on|off]\n\
                                 orbitctl light keylight bri <0-255>\n\
                                 orbitctl light keylight warmth <0-1>   # 0 white, 1 incandescent"
                            );
                            std::process::exit(2);
                        }
                    };
                    if matches!(want, "bri" | "brightness") {
                        match rest.get(1).and_then(|v| v.parse::<i32>().ok()) {
                            Some(n) if (0..=255).contains(&n) => bri = n,
                            _ => {
                                println!("usage: orbitctl light keylight bri <0-255>");
                                std::process::exit(2);
                            }
                        }
                    }
                    if matches!(want, "warmth" | "warm") {
                        match rest.get(1).and_then(|v| v.parse::<f64>().ok()) {
                            Some(n) if (0.0..=1.0).contains(&n) => warmth = n,
                            _ => {
                                println!("usage: orbitctl light keylight warmth <0-1>");
                                std::process::exit(2);
                            }
                        }
                    }
                    let j: String = proxy.call("LightKeylight", &(on, bri, warmth)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("keyboard light: {}", if v["on"].as_bool().unwrap_or(false) { "on" } else { "off" });
                    println!("brightness    : {}", v["brightness"]);
                    println!("warmth        : {}", v["warmth"]);
                    println!("colour        : {}", v["rgb"]);
                    println!("bottom edge   : {} LEDs", v["leds"]);
                    if let Some(n) = v["note"].as_str() {
                        println!("\nnote: {n}");
                    }
                }
                "color" | "colour" => {
                    // Three numbers, and an optional duration. Parsed here rather than passed
                    // through, so a typo is a message instead of a black strip.
                    let nums: Vec<u8> = rest.iter().take(3).filter_map(|a| a.parse().ok()).collect();
                    if nums.len() != 3 {
                        println!("usage: orbitctl light color <r> <g> <b> [ms]   # each 0-255");
                        std::process::exit(2);
                    }
                    let ms: u32 = rest.get(3).and_then(|a| a.parse().ok()).unwrap_or(0);
                    let _: bool =
                        proxy.call("LightColor", &(nums[0], nums[1], nums[2], ms)).await?;
                    if ms == 0 {
                        println!("held — `orbitctl light clear` hands the strip back");
                    } else {
                        println!("shown for {ms} ms");
                    }
                }
                "effect" | "fx" => {
                    let Some(name) = rest.first() else {
                        println!("usage: orbitctl light effect <name|number>");
                        println!("       the strip will not serve its effect list, so a number works too");
                        std::process::exit(2);
                    };
                    match proxy.call::<_, _, bool>("LightEffect", &(name.as_str(),)).await {
                        Ok(_) => println!("effect: {name}"),
                        // The daemon's error names every effect it knows, which is the useful part —
                        // print it rather than a generic failure.
                        Err(e) => {
                            println!("{e}");
                            std::process::exit(1);
                        }
                    }
                }
                "clear" | "release" => {
                    let _: bool = proxy.call("LightClear", &()).await?;
                    println!(
                        "released — WLED restores its own effect about 2 s after the last frame"
                    );
                }
                "selftest" | "test" => {
                    let out: String = proxy.call("LightSelfTest", &()).await?;
                    println!("{out}");
                }
                other => {
                    println!("unknown: light {other}");
                    println!(
                        "usage: orbitctl light status | sources | source <id> | clear | selftest\n\
                         orbitctl light color <r> <g> <b> [ms] | effect <name>\n\
                         orbitctl light notify-flash on|off\n\
                         orbitctl light keylight [on|off] | keylight bri <0-255> | keylight warmth <0-1>"
                    );
                    std::process::exit(2);
                }
            }
        }

        "esp" | "home" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            let rest: Vec<String> = std::env::args().skip(3).collect();
            match sub.as_str() {
                "status" | "" => {
                    let j: String = proxy.call("EspStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if !v["reachable"].as_bool().unwrap_or(false) {
                        println!(
                            "not reachable: {}",
                            v["reason"].as_str().unwrap_or("no reason given")
                        );
                        return Ok(());
                    }
                    let raw = &v["raw"];
                    println!(
                        "reachable   clock {}  up {}s  heap {}  rssi {} dBm",
                        raw["t"].as_str().unwrap_or("?"),
                        raw["up"].as_u64().unwrap_or(0),
                        raw["heap"].as_u64().unwrap_or(0),
                        raw["rssi"].as_i64().unwrap_or(0),
                    );
                    println!(
                        "ntp {}   stagger {} ds   queue {}   boot #{} ({})",
                        if v["ntp_locked"].as_bool().unwrap_or(false) { "locked" } else { "NOT locked" },
                        v["stagger_ds"].as_u64().unwrap_or(0),
                        v["queue_depth"].as_u64().unwrap_or(0),
                        raw["boots"].as_u64().unwrap_or(0),
                        raw["rst"].as_str().unwrap_or("?"),
                    );
                    // The measured line, when the firmware exposes it. This is the difference between
                    // "flip the light" and "turn the light on", so it is worth stating plainly.
                    let st: String = proxy.call("EspState", &()).await.unwrap_or_default();
                    if let Ok(sv) = serde_json::from_str::<serde_json::Value>(&st) {
                        if sv["available"].as_bool().unwrap_or(false) {
                            let relays = sv["relays"].as_object();
                            let shown = relays
                                .map(|m| {
                                    let mut keys: Vec<&String> = m.keys().collect();
                                    keys.sort();
                                    keys.iter()
                                        .map(|k| {
                                            format!(
                                                "{k}:{}",
                                                if m[*k].as_bool().unwrap_or(false) { "on" } else { "off" }
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                        .join("  ")
                                })
                                .unwrap_or_default();
                            println!(
                                "\nrelays ({})   {}",
                                sv["source"].as_str().unwrap_or("?"),
                                shown
                            );
                            if let Some(f) = sv["fan_speed"].as_u64() {
                                println!("fan          {f}");
                            }
                        } else {
                            println!("\nno relay state: this firmware cannot report it, so only `flip` works");
                        }
                    }
                    if !raw["log"].is_null() {
                        println!("\nrecent device log:");
                        for e in raw["log"].as_array().cloned().unwrap_or_default().iter().take(8) {
                            println!(
                                "  {:<6} {:<4} {}",
                                e["t"].as_str().unwrap_or("--:--"),
                                e["s"].as_str().unwrap_or("?"),
                                e["m"].as_str().unwrap_or("")
                            );
                        }
                    }
                }

                "relay" => {
                    let n: i32 = rest.first().and_then(|s| s.parse().ok()).unwrap_or(0);
                    let what = rest.get(1).map(|s| s.as_str()).unwrap_or("");
                    let kind = match what {
                        "on" => "relay-on",
                        "off" => "relay-off",
                        "flip" | "toggle" => "relay",
                        _ => {
                            println!("usage: orbitctl esp relay <1-3> on|off|flip");
                            std::process::exit(2);
                        }
                    };
                    let ok: bool = proxy.call("EspCommand", &(kind, n)).await?;
                    println!(
                        "{}",
                        if ok {
                            if what == "flip" || what == "toggle" {
                                format!("flipped relay {n}")
                            } else {
                                format!("relay {n} {what}")
                            }
                        } else {
                            format!("relay {n}: the device refused it")
                        }
                    );
                }

                "fan" | "dim" | "ac" => {
                    let n: i32 = rest.first().and_then(|s| s.parse().ok()).unwrap_or(-1);
                    if n < 0 {
                        println!("usage: orbitctl esp {sub} <value>");
                        std::process::exit(2);
                    }
                    let ok: bool = proxy.call("EspCommand", &(sub.as_str(), n)).await?;
                    println!("{}", if ok { format!("{sub} {n}") } else { "refused".into() });
                }

                "wake" => {
                    let ok: bool = proxy.call("EspCommand", &("wake", 0i32)).await?;
                    println!("{}", if ok { "wake-on-LAN sent" } else { "refused" });
                }

                // The room changed somewhere the daemon did not see — tell the phone now rather than on
                // its next 2 s poll. Called by orbit-speaker.py when it relays a hub voice command.
                "announce" => {
                    let _: bool = proxy.call("AnnounceRoom", &()).await?;
                    println!("announced");
                }

                "action" => {
                    let id: u8 = rest.first().and_then(|s| s.parse().ok()).unwrap_or(255);
                    let j: String = proxy.call("EspAction", &(id,)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j).unwrap_or_default();
                    println!(
                        "{}{}",
                        v["did"].as_str().unwrap_or("done"),
                        if v["absolute"].as_bool().unwrap_or(false) { "" } else { "  (a flip, not a set)" }
                    );
                    if let Some(note) = v["note"].as_str() {
                        println!("note: {note}");
                    }
                }

                "alarms" => {
                    let j: String = proxy.call("EspAlarms", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let arr = v.as_array().cloned().unwrap_or_default();
                    // Only the slots in use. All ten are always returned, and printing seven empty
                    // rows buries the one that matters.
                    let used: Vec<&serde_json::Value> =
                        arr.iter().filter(|a| a["en"].as_i64().unwrap_or(0) != 0).collect();
                    if used.is_empty() {
                        println!("no schedules are enabled on the device ({} slots, all empty)", arr.len());
                        println!("these are read-only here: Orbit schedules through profiles instead.");
                        return Ok(());
                    }
                    println!("device schedules (read-only):");
                    for a in used {
                        println!(
                            "  slot {}  {:02}:{:02}  days 0x{:02x}  action {}",
                            a["id"].as_i64().unwrap_or(-1),
                            a["h"].as_i64().unwrap_or(0),
                            a["m"].as_i64().unwrap_or(0),
                            a["d"].as_i64().unwrap_or(0),
                            a["a"].as_array().map(|v| v.len()).unwrap_or(0),
                        );
                    }
                }

                "selftest" => {
                    let s: String = proxy.call("EspSelfTest", &()).await?;
                    println!("{s}");
                }

                other => {
                    println!("unknown: esp {other}");
                    println!(
                        "usage: orbitctl esp status | relay <1-3> on|off|flip | fan <0-4>\n\
                                         dim <0-2> | ac <button> | wake | action <id>\n\
                                         alarms | selftest"
                    );
                    std::process::exit(2);
                }
            }
        }

        // ── room profiles ───────────────────────────────────────────────────
        "profile" | "profiles" | "room" => {
            let sub = std::env::args().nth(2).unwrap_or_else(|| "list".into());
            let rest: Vec<String> = std::env::args().skip(3).collect();
            match sub.as_str() {
                "list" | "" => {
                    let j: String = proxy.call("Profiles", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let active = v["active"].as_str().unwrap_or("");
                    let arr = v["profiles"].as_array().cloned().unwrap_or_default();
                    if arr.is_empty() {
                        println!("no profiles defined. They live in ~/.config/orbit/profiles.json");
                        return Ok(());
                    }
                    for p in arr {
                        let name = p["name"].as_str().unwrap_or("?");
                        println!(
                            "  {}{:<16} {} step(s)",
                            if name == active { "* " } else { "  " },
                            name,
                            p["steps"].as_array().map(|s| s.len()).unwrap_or(0),
                        );
                    }
                    if !active.is_empty() {
                        println!("\n* = applied most recently");
                    }
                }
                "apply" | "run" => {
                    let name = rest.join(" ");
                    if name.is_empty() {
                        println!("usage: orbitctl profile apply <name>");
                        std::process::exit(2);
                    }
                    let j: String = proxy.call("ApplyProfile", &(name.as_str(),)).await?;
                    let v: serde_json::Value = serde_json::from_str(&j).unwrap_or_default();
                    println!(
                        "{}: {} step(s) run, {} skipped",
                        name,
                        v["ran"].as_u64().unwrap_or(0),
                        v["skipped"].as_u64().unwrap_or(0),
                    );
                    for e in v["errors"].as_array().cloned().unwrap_or_default() {
                        println!("  ! {}", e.as_str().unwrap_or(""));
                    }
                }
                "reload" => {
                    let n: u32 = proxy.call("ReloadProfiles", &()).await?;
                    println!("{n} profile(s) loaded");
                }
                other => {
                    println!("unknown: profile {other}");
                    println!("usage: orbitctl profile list | apply <name> | reload");
                    std::process::exit(2);
                }
            }
        }

        "ambient" => {
            let arg = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match arg.as_str() {
                "on" | "start" => {
                    // `on <mode>` is one command because switching the lighting on and choosing how it
                    // should look is one intention; the mode is set first so the very first frame is
                    // already the one that was asked for.
                    if let Some(mode) = std::env::args().nth(3) {
                        let applied: String = proxy.call("AmbientMode", &(mode.as_str(),)).await?;
                        println!("mode: {applied}");
                    }
                    let _: bool = proxy.call("AmbientStart", &()).await?;
                    println!("ambient audio on — the strip now follows what the laptop plays");
                }
                "off" | "stop" => {
                    let _: bool = proxy.call("AmbientStop", &()).await?;
                    println!("ambient audio off — the strip goes back to the screen grabber");
                }
                "mode" => {
                    // No argument reads rather than errors, so this doubles as "which mode am I in".
                    let want = std::env::args().nth(3).unwrap_or_default();
                    let applied: String = proxy.call("AmbientMode", &(want.as_str(),)).await?;
                    println!("mode: {applied}");
                    let j: String = proxy.call("AmbientStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("{}", v["mode_note"].as_str().unwrap_or(""));
                    if want.is_empty() {
                        println!("\nchoose with: orbitctl ambient mode {}", v["modes"].as_str().unwrap_or(""));
                    }
                }
                _ => {
                    let j: String = proxy.call("AmbientStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("running : {}", v["running"].as_bool().unwrap_or(false));
                    println!("mode    : {}", v["mode"].as_str().unwrap_or("?"));
                    // Not the same question as `running`, and the difference is the one people ask
                    // about: an engine can be running and driving nothing (music paused, or the
                    // strip refusing frames inside its grace period).
                    println!(
                        "driving : {}",
                        v["live_mode"].as_str().unwrap_or("nothing — no frame has landed recently")
                    );
                    println!("frames  : {}", v["frames"].as_u64().unwrap_or(0));
                    if v["family"].as_str() == Some("screen") {
                        println!("monitor : {}", v["screen_monitor"].as_str().unwrap_or("?"));
                        // Two counters, deliberately both printed. `frames` is ticks — always 20 a
                        // second — and `grabbed` is how often new pixels actually arrived. Only the
                        // second one can answer "is it following the screen?", and printing just the
                        // first is how a completely dead grabber looked healthy for a week.
                        println!("grabbed : {}", v["grabbed"].as_u64().unwrap_or(0));
                        match v["grab_age_ms"].as_u64() {
                            Some(ms) => println!("last px : {ms} ms ago"),
                            None => println!("last px : never — no frame has arrived from Mutter"),
                        }
                    }
                    if let Some(r) = v["screen_reason"].as_str() {
                        println!("screen  : unavailable — {r}");
                    }
                    println!("last rgb: {}", v["last_rgb"]);
                    if v["split"].as_bool().unwrap_or(false) {
                        println!("left    : {}", v["last_left"]);
                        println!("right   : {}", v["last_right"]);
                    } else {
                        println!("split   : no — the engine is reporting one colour only");
                    }
                    println!("\n{}", v["source"].as_str().unwrap_or(""));
                    if let Some(t) = v["mode_note"].as_str() {
                        println!("\nmode: {t}");
                    }
                    if let Some(t) = v["stereo"].as_str() {
                        println!("\n{t}");
                    }
                }
            }
        }
        // The one command in this tool that leaves a recording on disk, and the one place a person
        // can hear what the microphone across the room actually delivers. "The accuracy dropped" is
        // not answerable from a log: the first question is whether the recogniser is bad or the
        // audio is, and only an ear settles that.
        "mic" => {
            let arg = std::env::args().nth(2).unwrap_or_else(|| "record".into());
            match arg.as_str() {
                "record" => {
                    // Flags anywhere after the subcommand, so `mic record --keep 4` and
                    // `mic record 4 --keep` both work — nobody remembers an order.
                    let args: Vec<String> = std::env::args().skip(3).collect();
                    let keep = args.iter().any(|a| a == "--keep" || a == "-k");
                    let secs: f64 = args
                        .iter()
                        .find(|a| !a.starts_with('-'))
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(6.0);

                    // Printed *before* the call, because the daemon starts capturing the instant it
                    // is asked. A prompt that appeared afterwards would be an apology, not a cue.
                    println!("recording {secs:.0}s from the wake microphone.");
                    println!("SPEAK NOW — say a command the way you normally would, e.g.");
                    println!("  \"turn on the main light\"   or   \"what is the time\"\n");
                    let j: String = proxy.call("MicRecord", &secs).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if !v["ok"].as_bool().unwrap_or(false) {
                        eprintln!("could not record: {}", v["error"].as_str().unwrap_or("?"));
                        std::process::exit(1);
                    }
                    let raw = v["raw"].as_str().unwrap_or("");
                    let levelled = v["levelled"].as_str().unwrap_or("");
                    let l = &v["levels"];
                    let snr = l["snr_db"].as_f64().unwrap_or(0.0);
                    let gain = l["gain"].as_f64().unwrap_or(1.0);
                    let clipped = l["clipped"].as_u64().unwrap_or(0);

                    // Fractions of full scale are the honest unit — the recogniser sees samples, not
                    // decibels — but nobody reads 0.0834 as "8%", so both are printed.
                    let pct = |k: &str| l[k].as_f64().unwrap_or(0.0) * 100.0;
                    println!("captured {:.1}s\n", l["secs"].as_f64().unwrap_or(0.0));
                    println!("  peak   : {:5.1}% of full scale", pct("peak"));
                    println!("  speech : {:5.1}%  (95th percentile of frame RMS)", pct("speech"));
                    println!("  noise  : {:5.1}%  (the room with nobody talking)", pct("noise"));
                    println!("  SNR    : {snr:5.1} dB");
                    println!("  gain   : {gain:5.1}x would be applied before the recogniser");
                    println!("  clipped: {clipped} samples at full scale");

                    // The verdict, in the order the problems actually matter. Clipping first: it is
                    // the only one of the three that no amount of later processing can undo.
                    println!("\nverdict:");
                    if clipped > 0 {
                        println!(
                            "  CLIPPED. {clipped} samples hit the rail, and clipping cannot be\n  \
                             undone by anything downstream — the waveform is gone, not quiet. Turn\n  \
                             the INMP441's gain down or move it further away."
                        );
                    }
                    if snr < 15.0 {
                        println!(
                            "  The AUDIO is the limiting factor ({snr:.1} dB SNR). Below about 15 dB a\n  \
                             small acoustic model is guessing at consonants, and no change of\n  \
                             recogniser will fix that. Move the microphone closer to where you speak,\n  \
                             or quieten what is making the floor."
                        );
                    } else if snr < 25.0 {
                        println!(
                            "  Marginal ({snr:.1} dB SNR). Usable, but the recogniser is working with\n  \
                             less than it wants — expect it to lose short words. Closer is better."
                        );
                    } else {
                        println!(
                            "  The audio is NOT what is limiting accuracy ({snr:.1} dB SNR). If words\n  \
                             are being misheard, that is the model, not the microphone."
                        );
                    }
                    if gain >= 6.0 {
                        println!(
                            "  The signal arrived far too quiet — it needs {gain:.0}x to reach a usable\n  \
                             level, and that multiplies the room noise by {gain:.0}x along with the\n  \
                             voice. Gain applied at the microphone would be strictly better."
                        );
                    }

                    // Both files, announced, in this order on purpose: the raw one is what the
                    // microphone sends and the levelled one is what the recogniser is given, and the
                    // difference between the two is usually the whole diagnosis.
                    println!("\nplaying the RAW capture — what the microphone delivered…");
                    play(raw).await;
                    println!("playing the LEVELLED capture — what the recogniser is given…");
                    play(levelled).await;

                    // Said plainly, because everywhere else in this codebase a recording is deleted
                    // the moment it has been transcribed. This command is the deliberate exception,
                    // and an exception nobody is told about is a surprise.
                    if keep {
                        println!("\nkept (--keep):\n  raw      {raw}\n  levelled {levelled}");
                        // Pointed at rather than run from here. `orbitctl` speaks D-Bus and nothing
                        // else — shelling out to a Python recogniser would put a second, differently
                        // configured copy of the ASR stack inside the CLI, and the whole value of the
                        // comparison is that it uses the same models the daemon does.
                        println!(
                            "\nto see what each recogniser makes of this exact audio:\n  \
                             python3 tools/orbit-asr-compare.py {raw} {levelled}\n\
                             it runs Vosk (streaming) and Whisper (the fallback) over the same file\n\
                             and prints both transcripts side by side, with timings."
                        );
                    } else {
                        for p in [raw, levelled] {
                            let _ = std::fs::remove_file(p);
                        }
                        println!(
                            "\nthe recordings were written to {raw} and {levelled}\n\
                             and have now been DELETED. Pass --keep to hold on to them."
                        );
                    }
                }
                other => {
                    eprintln!("usage: orbitctl mic record [secs] [--keep]");
                    eprintln!("  unknown: {other}");
                    std::process::exit(2);
                }
            }
        }
        "voice" => {
            let arg = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match arg.as_str() {
                "status" => {
                    let j: String = proxy.call("VoiceStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    println!("speech recognition : {}", v["speech_recognition"].as_str().unwrap_or("?"));
                    println!("speak replies      : {}", v["speak_replies"].as_bool().unwrap_or(false));
                    println!("\ncommands:");
                    for c in v["commands"].as_array().cloned().unwrap_or_default() {
                        println!(
                            "  {:<16} [{:<8}] {}",
                            c["name"].as_str().unwrap_or("?"),
                            c["risk"].as_str().unwrap_or("?"),
                            c["does"].as_str().unwrap_or("")
                        );
                    }
                    println!("\n{}", v["note"].as_str().unwrap_or(""));
                }
                "listen" => {
                    let secs: f64 =
                        std::env::args().nth(3).and_then(|v| v.parse().ok()).unwrap_or(4.0);
                    println!("listening for {secs}s…");
                    let j: String = proxy.call("VoiceListen", &secs).await?;
                    print_voice(&j)?;
                }
                "say" => {
                    // Text instead of speech: exercises understanding and acting without a mic.
                    let text = std::env::args().skip(3).collect::<Vec<_>>().join(" ");
                    let j: String = proxy.call("VoiceCommand", &text.as_str()).await?;
                    print_voice(&j)?;
                }
                "speak" => {
                    let on = std::env::args().nth(3).map(|v| v == "on").unwrap_or(false);
                    let _: bool = proxy.call("SetVoiceSpeak", &on).await?;
                    println!("spoken replies {}", if on { "on" } else { "off" });
                }
                other => {
                    eprintln!("usage: orbitctl voice <status|listen [secs]|say <text>|speak on|off>");
                    eprintln!("  unknown: {other}");
                    std::process::exit(2);
                }
            }
        }
        // ── unlocking the laptop with the phone's fingerprint ───────────────
        //
        // Enrolment ends with a file and a command to type, not with a key installed. That is the
        // whole of UNLOCK_DESIGN.md §3: a key this process could put into /etc is a key malware
        // running as this user could put into /etc, and then the phone stops being the thing that
        // authorises an unlock. So `enroll` writes a staging file and prints the `sudo` line, and
        // the user runs it.
        "unlock" => {
            let arg = std::env::args().nth(2).unwrap_or_else(|| "status".into());
            match arg.as_str() {
                "enroll" | "enrol" => {
                    let user = auth::relay::own_username().ok_or(
                        "cannot work out which account this is, so an enrolment could not be named",
                    )?;
                    eprintln!("asking the phone for its unlock public key — approve the prompt on it");
                    let j: String = proxy.call("UnlockEnroll", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    if !v["ok"].as_bool().unwrap_or(false) {
                        eprintln!("no key: {}", v["error"].as_str().unwrap_or("the phone refused"));
                        std::process::exit(1);
                    }
                    let b64 = v["publicKey"].as_str().unwrap_or_default();
                    let device = v["device"].as_str();
                    let der = {
                        use base64::Engine as _;
                        base64::engine::general_purpose::STANDARD.decode(b64)?
                    };
                    let staged = staging_path();
                    if let Some(d) = staged.parent() {
                        std::fs::create_dir_all(d)?;
                    }
                    std::fs::write(&staged, auth::keyfile::render(&user, device, &der))?;

                    println!("the phone's key is staged at {}", staged.display());
                    println!("  account   {user}");
                    println!("  phone     {}", device.unwrap_or("?"));
                    println!("  key       {} bytes, P-256 SubjectPublicKeyInfo", der.len());
                    println!();
                    println!("It is NOT in use yet, and nothing about how this laptop unlocks has");
                    println!("changed. Read the file, then install it as root — a key under $HOME");
                    println!("could be replaced by anything running as you, which would undo the");
                    println!("whole design (docs/UNLOCK_DESIGN.md §3):");
                    println!();
                    println!("  cat {}", staged.display());
                    println!("  sudo install -o root -g root -m 0755 -d /etc/orbit");
                    println!(
                        "  sudo install -o root -g root -m 0644 {} {}",
                        staged.display(),
                        auth::keyfile::INSTALLED_PATH
                    );
                    println!();
                    println!("Then `orbitctl unlock status` to check it is trusted, and see");
                    println!("docs/UNLOCK_DESIGN.md for the PAM line and the safety drill. The PAM");
                    println!("line is the only thing that changes how this laptop unlocks, and");
                    println!("Orbit does not install it.");
                }
                "revoke" => {
                    let j: String = proxy.call("UnlockRevoke", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    let staged = staging_path();
                    let removed = std::fs::remove_file(&staged).is_ok();
                    if v["told_phone"].as_bool().unwrap_or(false) {
                        println!("the phone was asked to destroy its unlock key");
                    } else {
                        println!("no phone is connected, so it could not be told — do it in the app");
                    }
                    if removed {
                        println!("the staged key at {} was deleted", staged.display());
                    }
                    // Said plainly, because a command called `revoke` that leaves the key installed
                    // would be worse than no command at all.
                    let installed = auth::keyfile::installed_path();
                    if installed.exists() {
                        println!();
                        println!("THE ENROLLED KEY IS STILL INSTALLED. Until it is gone, a phone");
                        println!("still holding the private half would still be accepted. Only root");
                        println!("can remove it:");
                        println!();
                        println!("  sudo rm {}", installed.display());
                    } else {
                        println!("no key is installed at {}, so nothing is enrolled", installed.display());
                    }
                }
                _ => {
                    let j: String = proxy.call("UnlockStatus", &()).await?;
                    let v: serde_json::Value = serde_json::from_str(&j)?;
                    // The key file is checked **here**, not taken from the daemon's answer.
                    //
                    // The daemon runs as a systemd user unit with `ProtectKernelTunables=yes`, which
                    // puts it in a user namespace where every root-owned file reports uid 65534 — so
                    // it cannot see the ownership §3 requires and says so rather than guessing. This
                    // process is an ordinary one and sees the real filesystem, which makes it the
                    // right place to answer the question a person is actually asking: *would the
                    // helper accept this key?* Same code, `auth::keyfile`, as the helper runs.
                    let installed = auth::keyfile::installed_path();
                    println!("key file   {}", installed.display());
                    match auth::keyfile::load(&installed) {
                        Ok(e) => {
                            println!("           enrolled and trusted — root-owned, and neither you");
                            println!("           nor anything running as you can rewrite it");
                            println!("  account  {}", e.user);
                            println!("  phone    {}", e.device.as_deref().unwrap_or("not recorded"));
                        }
                        Err(auth::keyfile::KeyFileError::Missing) => {
                            println!("           not enrolled — run `orbitctl unlock enroll`");
                        }
                        Err(e) => {
                            println!("           PRESENT BUT THE HELPER WOULD REFUSE IT");
                            println!("  {}", e.as_str());
                        }
                    }
                    let k = &v["key"];
                    if k["trust_checked_here"].as_bool() == Some(false) {
                        // Worth one line: the plugin list and the extension read the daemon's
                        // answer, and it is a weaker one than this.
                        println!("           (the daemon reports this key as `{}` — it is sandboxed",
                                 if k["enrolled"].as_bool().unwrap_or(false) { "present" } else { "absent" });
                        println!("           and cannot check ownership. The line above is the one");
                        println!("           that matters.)");
                    }
                    let staged = staging_path();
                    if staged.exists() {
                        println!("staged     {} (not in use; install it as root)", staged.display());
                    }

                    let sessions = v["sessions"].as_array().cloned().unwrap_or_default();
                    if sessions.is_empty() {
                        println!("session    no phone connected — an unlock request cannot be delivered");
                    } else {
                        let names: Vec<&str> = sessions.iter().filter_map(|s| s.as_str()).collect();
                        println!("session    {}", names.join(", "));
                    }
                    if v["phone_reported_key_invalidated"].as_bool().unwrap_or(false) {
                        println!("phone key  DESTROYED — the phone says a fingerprint was added or removed");
                        println!("           since enrolment. Re-enrol.");
                    }

                    let r = &v["rate_limit"];
                    print!(
                        "prompts    {} of {} used in the last {}s",
                        r["prompts_in_window"], r["max_in_window"], r["window_secs"]
                    );
                    match r["backoff_secs_left"].as_u64() {
                        Some(secs) => println!("; BACKED OFF for another {secs}s"),
                        None => println!(
                            "; {} unanswered in a row (of {} before a backoff)",
                            r["unanswered_in_a_row"], r["unanswered_limit"]
                        ),
                    }

                    let c = &v["counters"];
                    println!(
                        "counters   {} prompts raised, {} signatures returned, {} denied, {} timed out, {} rate-limited",
                        c["prompts_raised"], c["signatures_returned"], c["denied_on_the_phone"],
                        c["timed_out"], c["refused_by_the_rate_limit"]
                    );
                    if let Some(l) = v["last_outcome"].as_object() {
                        println!(
                            "last       {} ({}s ago)",
                            l["what"].as_str().unwrap_or("?"), l["secs_ago"]
                        );
                    }
                    println!();
                    println!("A signature returned is not an unlock. The daemon is untrusted transport");
                    println!("here: only orbit-unlock-helper, which PAM runs, verifies anything.");
                }
            }
        }
        "introspect" => {
            let p = zbus::Proxy::new(&conn, DEST, PATH, "org.freedesktop.DBus.Introspectable").await?;
            let xml: String = p.call("Introspect", &()).await?;
            println!("{xml}");
        }
        _ => {
            eprintln!(
                "usage: orbitctl <command>\n\
                 \n\
                 status        summary of the capability manifest (default)\n\
                 paths         measure every transport path now\n\
                 link          share a URL with the phone (list | send | auto)\n\
                 features      per-feature link verdict, with reasons\n\
                 plugins       registered plugins and their state\n\
                 cost          performance matrix: measured cost per plugin\n\
                 snapshot      current data from every plugin\n\
                 identity      our device id and TLS fingerprint\n\
                 announce      broadcast our identity on every interface\n\
                 peers         devices seen so far\n\
                 sessions      devices connected right now\n\
                 selftest      loopback mutual-TLS handshake check\n\
                 caps          full manifest as pretty JSON\n\
                 limitations   what is not working, and why\n\
                 ping          liveness check\n\
                 introspect    raw D-Bus introspection XML\n\
                 unlock        phone-fingerprint unlock: status | enroll | revoke\n\
                 \n\
                 PHASE 3\n\
                 clipboard     clipboard history (alias: clip)\n\
                 copy <text>   push text into the clipboard and forward it
  deskmedia     control THIS laptop's players from here or the phone (alias: dm)
                Firefox, VLC, anything with MPRIS — play/pause/skip/seek/volume
  link          send a link to the phone, or list ones that arrived:
                list | send <url> [title] | auto on|off
  notes         sticky notes shared with the phone, where each is a notification
                you can reply to: list | add <text> | edit <id> <text> | rm <id>
  phone         control the phone from here, over ADB: status | tap X Y
                | swipe X1 Y1 X2 Y2 [ms] | key <name> | type <text> | wake
                (injecting input needs a privilege no Android app can hold, so
                this uses ADB the same way scrcpy does)
  commands      commands the phone can run on this laptop: list | reload | run <id>
                defined in ~/.config/orbit/commands.json — the phone only ever
                sends an id, never a command line
  photos        new photos from the phone: list | refresh [n] | get <id>
                | auto on|off   (thumbnails arrive automatically; originals on request)
  call          answer, reject or hang up the phone's calls from here:
                call | call answer | call reject | call hangup
                answering sends KEYCODE_HEADSETHOOK, ending sends KEYCODE_ENDCALL, and
                each is refused unless the phone's own call state allows it.
                THESE NEED THE USB CABLE: they are key events injected over ADB, which
                is the only route Android offers a laptop. Over Wi-Fi alone they refuse.
                Telephony calls only: a WhatsApp call reads as idle here, and its own
                notification buttons are what work for those. Moving a call's audio
                between the earpiece, the speaker and the laptop was removed — the
                phone's own in-call screen does it, and did it better.
  call duck     what a call does to *this laptop's* audio: duck [on|off|floor <5-90>|test]
                a ring slides the laptop's volume down to the floor (25% by default,
                and never *up* if it is already quieter), answering pauses what is
                playing and puts the volume back — the call comes out of this laptop
                over Bluetooth, so leaving it ducked quietens the caller. When the call
                ends the level from before it is restored exactly; anything changed
                during the call is discarded on purpose. Needs no cable: it runs on
                what the phone reports about its own audio mode, so WhatsApp counts too.
                `duck test [ringing|in-call] [ms]` asks the phone to hold a real call
                audio mode for a few seconds, so this can be checked without a call
  ring [stop]   make the phone ring so you can find it. Overrides silent mode
                and stops itself after a minute
  hunt [stop]   warmer/colder hunting for the phone, using the strength of a
                Bluetooth beacon it advertises on request. Live readout; Ctrl-C
                stops it. Direction only \u{2014} RSSI cannot honestly be turned into a
                distance indoors, so it never claims metres
  sms           SMS: list conversations, read a thread, send a reply
                sms | sms read <id|name> | sms send <id|name|number> <text>
  doc           multi-page document drafts, from pages scanned on the phone:
                list | show <id> | set <id> <page>
                  [--corners 'x,y x,y x,y x,y' | --auto | --full]
                  [--rotate N] [--mode auto|colour|grey|mono]
                order <id> <p,p,..> | remove <id> <page> | restore <id> <page>
                finish <id> [name] [--ocr]   (OCR is off unless asked for)
                discard <id>
                the editor's half — every one of these is what the visual editor
                will drive, which is why they work from here first:
                ocr <id> [page] [--force]    recognise text, keeping word boxes
                text <id> [page] [--boxes]   read it back, corrections applied
                fix <id> <page> <word#> <text>   correct one word
                history <id> | undo <id> | redo <id>
                check <id>                   what is on disk vs what the index claims
                export <id> [text|json]      the text, without making a PDF
  copy-image [device]
                send the image on the clipboard to the phone. Manual on purpose:
                text syncs by itself, images are megabytes\n\
                 notifications what is in the phone's shade (alias: notifs)\n\
                 notify-labels the categoriser's audit trail: inputs -> class -> why\n\
                 notify-sync   ask the phone to re-post its shade\n\
                 dn [on|off]   desktop notifications: post phone notifications into GNOME's\n\
                               own tray, live, like any other Linux notification\n\
                 dismiss <key> dismiss one notification\n\
                 reply <key> <text>\n\
                 media         now playing, with an extrapolated playhead, plus what\n\
                               the phone reports about its own music output\n\
                 media mute on|off\n\
                               silence the PHONE's speaker without changing its level.\n\
                               `orbitctl dm mute` is the same switch for this laptop.\n\
                               Two switches on purpose: a capture taps the monitor, so\n\
                               muting one end leaves the other playing.\n\
                 play | pause | toggle | next | previous\n\
                 seek <ms> | volume <index>\n\
                 send <path> [device]   offer a file to the phone\n\
                 transfers     transfers in flight and recent history\n\
                 cancel <id>   stop a transfer\n\
                 phonecost     the phone's own measured cost reports\n\
                 cost-request  ask the phone for a cost report now\n\
                 \n\
                 PHASE 5\n\
                 streams       live streams; says whether the byte count is measured before or\n\
                 \x20             after the pipeline, because those are different claims\n\
                 stop-stream <webcam|mirror-in|mirror-out|audio-in|audio-out>\n\
                               `audio-in` is the phone's playback audio played on this\n\
                               laptop's default sink, so one Bluetooth headset paired to\n\
                               the laptop hears both machines. Started from the phone\n\
                               (Orbit notification -> Share audio). Phone CALLS are not\n\
                               carried: Android excludes them from playback capture.\n\
                 audio-out     the other direction: this laptop's sound played on the\n\
                               phone, so the phone is a speaker for it (alias: speaker)\n\
                               status | on | off\n\
                               Uncompressed PCM, because a codec would pay for its\n\
                               bandwidth in delay. Silence is not sent, so leaving it on\n\
                               is nearly free until something plays. Cannot run at the\n\
                               same time as `audio-in` — together they are a feedback loop.\n\
                 otp           one-time codes: status | take | clear\n\
                               `take` prints the code to stdout and forgets it\n\
                 mirror        see the other device's screen: status | phone | forget | stop\n\
                 watch         live trace of the voice pipeline: wake word, what it heard,
                               which engine, and what it did\n\
                 match <words> what a phrase WOULD do, without doing it — check a command
                               before saying it at the hardware\n\
                 send-tab      send the browser's current tab to the phone as a link\n\
                 trace         live trace of the voice pipeline: wake word, what it heard,\n\
                               which engine, and what it did\n\
                 wake          the wake word on this laptop: status | on | off | mute | unmute
              | words <name...>   Off by default. While a capture is live the
              strip glows, so the room can see the microphone is open
btaudio       the phone's sound out of this laptop, over Bluetooth hands-free
              (alias: handsfree)   status | on | off
              Call audio included — the routing is the phone's own, not an app's,
              which is the only way it can be: Android forbids third-party
              call-audio capture outright
proximity     lock this laptop when the phone leaves: status | on [secs] | off\n\
                 screen        the guard on THIS laptop's screen (the phone guards its own):\n\
                               status | passphrase | allow on|off | unlock | lock\n\
                 esp           the ESP8266 that runs the house (alias: home):\n\
                                status | relay <1-3> on|off|flip | fan <0-4> | dim <0-2>\n\
                                ac <button> | wake | action <id> | alarms | selftest\n\
                                `on`/`off` are absolute and idempotent; `flip` is the old toggle\n\
                 profile       room profiles: list | apply <name> | reload (alias: room)\n\
                 light         the LED strip (alias: strip):\n\
                                status | sources | source <id> | clear | selftest\n\
                                color <r> <g> <b> [ms] | effect <name> | notify-flash on|off\n\
                                keylight [on|off] | keylight bri <0-255> | keylight warmth <0-1>\n\
                                `keylight` holds the bottom edge — the 32 LEDs facing the\n\
                                desk — at a warm floor whatever else the strip is doing\n\
                                `sources` is the whole picture: what is driving the strip,\n\
                                what was asked for, and why anything unavailable is\n\
                 ambient       sound-reactive and screen-following lighting:\n\
                                status | on [mode] | off\n\
                               mode perimeter|edge|screen — perimeter lights the whole\n\
                               strip split left/right of the screen; edge lights only the\n\
                               two vertical edges as VU meters climbing from the bottom;\n\
                               screen ignores sound and gives every LED the colour of the\n\
                               part of the picture it sits next to (bias lighting)\n\
                 voice         speech control: status | listen [secs] | say <text> | speak on|off\n\
                 mic           record [secs] [--keep] — hear what the wake microphone hears,\n\
                               with its levels and an SNR verdict. The one command that\n\
                               writes a recording to disk; it is deleted after playing\n\
                               unless --keep is passed\n\
                 input         virtual input; OFF by default (this is desktop remote control)\n\
                               status | on [relative|virtual|<connector>] | off\n\
                               plain `on` binds to the primary screen so touch and absolute\n\
                               positioning work; `relative` is trackpad-only and cheaper\n\
                               type <text> | move <dx> <dy> | to <x> <y> | click | scroll [n]"
            );
            std::process::exit(2);
        }
    }
    Ok(())
}

/// Pick a thread from the conversation list by id, contact name or number fragment.
///
/// Ambiguity is an error rather than a choice: `orbitctl sms send ravi ...` with two Ravis in the list
/// must not pick one. The same rule lives in the daemon's `resolve_thread`; this copy exists so the CLI
/// can refuse before any D-Bus call is made and name the candidates it saw.
fn resolve_sms_thread(convs: &serde_json::Value, needle: &str) -> Result<i64, String> {
    let arr = convs.as_array().cloned().unwrap_or_default();
    if let Ok(id) = needle.parse::<i64>() {
        if arr.iter().any(|c| c["thread_id"].as_i64() == Some(id)) {
            return Ok(id);
        }
    }
    let lower = needle.to_lowercase();
    let hits: Vec<&serde_json::Value> = arr
        .iter()
        .filter(|c| {
            c["address"].as_str().unwrap_or("").to_lowercase().contains(&lower)
                || c["name"].as_str().unwrap_or("").to_lowercase().contains(&lower)
        })
        .collect();
    match hits.len() {
        0 => Err(format!("no conversation matching '{needle}'. Run `orbitctl sms` to refresh the list.")),
        1 => Ok(hits[0]["thread_id"].as_i64().unwrap_or(0)),
        _ => Err(format!(
            "'{needle}' matches {} conversations: {}. Use the thread id.",
            hits.len(),
            hits.iter()
                .take(5)
                .map(|c| {
                    let who = c["name"].as_str().filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| c["address"].as_str().unwrap_or("?"));
                    format!("{who} ({})", c["thread_id"].as_i64().unwrap_or(0))
                })
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Print the outcome of a phone-control call, or exit non-zero with its reason.
///
/// Shared because every one of these returns the same shape, and a control action that silently does
/// nothing is the failure mode worth guarding against.
fn report(json: String, success: &str) -> anyhow::Result<()> {
    let v: serde_json::Value = serde_json::from_str(&json)?;
    if v["ok"].as_bool().unwrap_or(false) {
        println!("{success}");
        Ok(())
    } else {
        println!("{}", v["error"].as_str().unwrap_or("failed"));
        std::process::exit(1);
    }
}
// `key=value`, where a value may be quoted and may contain spaces.
//
// An unquoted value runs to the **next field**, not to the next space. `heard=turn off the
// light.` is one value; taking `split_whitespace().next()` showed it as `turn` and made the
// trace's most important line — what it actually heard — useless. Free-text fields are now
// logged quoted as well, but the parser must not depend on that: journal lines already
// written are unquoted, and so is any log site that gets added with `%` rather than `?`.
fn trace_field(line: &str, key: &str) -> Option<String> {
    let at = line.find(&format!("{key}="))? + key.len() + 1;
    let rest = &line[at..];
    if let Some(stripped) = rest.strip_prefix('"') {
        return Some(stripped.split('"').next().unwrap_or("").to_string());
    }
    // Where does the next `some_key=` start? Only an identifier followed by `=` counts, so
    // an `=` inside the value itself does not end it.
    let b = rest.as_bytes();
    let mut cut = rest.len();
    for (i, c) in rest.char_indices() {
        if c != '=' || i == 0 {
            continue;
        }
        let mut j = i;
        while j > 0 && (b[j - 1].is_ascii_alphanumeric() || b[j - 1] == b'_') {
            j -= 1;
        }
        // An identifier, and it has to be a separate word — preceded by a space.
        if j < i && (j == 0 || b[j - 1] == b' ') {
            cut = j;
            break;
        }
    }
    Some(rest[..cut].trim().to_string())
}




#[cfg(test)]
mod trace_tests {
    use super::trace_field;

    /// The bug: `heard=turn off the light.` is one value, and the trace showed `turn`. What the
    /// assistant heard is the whole reason the trace exists.
    #[test]
    fn an_unquoted_value_runs_to_the_next_field() {
        let l = "INFO orbitd::voice: transcribed engine=whisper ms=1887 heard=Can you turn off the light?";
        assert_eq!(trace_field(l, "heard").as_deref(), Some("Can you turn off the light?"));
        assert_eq!(trace_field(l, "engine").as_deref(), Some("whisper"));
        assert_eq!(trace_field(l, "ms").as_deref(), Some("1887"));
    }

    #[test]
    fn a_value_followed_by_another_field_stops_there() {
        let l = "INFO orbitd::voice: voice command acted on heard=turn the light off outcome=Main light off.";
        assert_eq!(trace_field(l, "heard").as_deref(), Some("turn the light off"));
        assert_eq!(trace_field(l, "outcome").as_deref(), Some("Main light off."));
    }

    /// Quoted is what the daemon emits now, and it must still win — a quoted value may contain
    /// anything at all, including something that looks like a field.
    #[test]
    fn a_quoted_value_is_taken_whole() {
        let l = r#"INFO orbitd::voice: transcribed engine=whisper heard="turn it off gain=3" "#;
        assert_eq!(trace_field(l, "heard").as_deref(), Some("turn it off gain=3"));
    }

    /// The limit of the unquoted path, written down rather than papered over: a word followed by `=`
    /// inside the value is indistinguishable from the next field, so it ends the value early. This is
    /// unresolvable in a flat unquoted format — which is exactly why the daemon logs free text
    /// **quoted** (`heard = ?text`), and why the quoted path above is the one that has to be right.
    /// The unquoted path only has to be good enough for journal lines written before that change.
    #[test]
    fn an_equals_sign_inside_an_unquoted_value_ends_it_early() {
        let l = "INFO orbitd::voice: transcribed heard=set it to x=4 please";
        assert_eq!(trace_field(l, "heard").as_deref(), Some("set it to"));
    }

    #[test]
    fn a_missing_field_is_none_rather_than_empty() {
        assert_eq!(trace_field("INFO nothing here", "heard"), None);
    }
}
