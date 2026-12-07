//! Search-and-play — say what you want to hear and the laptop plays it.
//!
//! The phone sends a query; this searches YouTube on the laptop, hands back the top results, and opens
//! the chosen one in a browser tab. From that moment it is an ordinary MPRIS player, so everything
//! `deskmedia` already does — position, seek, per-player targeting — applies with no extra work.
//!
//! ## Why `yt-dlp` and not YouTube's own API
//!
//! Measured before it was built, because the whole feature stands or falls on this one call:
//!
//! ```text
//! $ yt-dlp "ytsearch5:jogi ji dheere dheere" --flat-playlist --skip-download \
//!     --print "%(id)s | %(duration)s | %(channel)s | %(title)s"
//! D7j5ugRDXfQ | 481.0 | Bollywood Classics | जोगी जी धीरे धीरे-हेमलता हिट साँग
//! rVZBikvB0Is | 205.0 | Saregama Hum Bhojpuri | Jogi Ji Dheere Dheere - Upbeat
//! sTwElepBjMg | 479.0 | Rajshri | Jogi Ji Dheere Dheere | Holi Song With Lyrics
//! ...
//! ```
//!
//! Five results in one call: no API key, no OAuth, no quota, no account tied to the user's identity.
//! And the results are **organic** — yt-dlp reports the search page's video results, so promoted slots
//! never appear. That was a requirement ("show top five non-sponsored results"), and it is satisfied by
//! choosing this tool rather than by filtering afterwards, which is the better place to satisfy it.
//!
//! `--flat-playlist` matters for latency: without it yt-dlp resolves every hit's full format list, which
//! is several seconds of work for data this never looks at.
//!
//! ## The query is an argument, never a command line
//!
//! The query arrives over the network from the phone. It is passed as a single `Command` argument with no
//! shell anywhere in the path, and the `ytsearchN:` prefix is built here rather than accepted from the
//! caller — otherwise a query of `10:rm -rf` would be asking for a different search than the one the
//! phone thinks it requested. The count is ours too, clamped, for the same reason.
//!
//! ## Same tab, and the one thing that made it possible
//!
//! Opening a **new** tab is one `xdg-open`. Reusing the tab Orbit opened last time means tracking that
//! tab and replacing it, and for a long time this module said so and served a new tab instead.
//!
//! What changed is that the mechanism already existed elsewhere: the browser extension holds a long
//! poll for per-tab media commands (`plugin::deskmedia::take_browser_commands`), and a `navigate`
//! command down that channel is exactly the missing piece. The division of labour is the important
//! part — **the daemon does not track the tab.** It queues an intent with `tab_id: 0`, and the
//! extension, which is the only thing that can watch a tab close, decides whether to reuse the tab it
//! remembers or open one.
//!
//! When the extension is not reporting there is nothing to queue to, so `xdg-open` is used and the
//! reply says a new tab was opened. A queued `navigate` that nothing is polling for is not a reused
//! tab; it is silence.

use std::sync::Arc;
use std::time::Duration;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::transport::CONTROL_PLANE;

/// How long to wait for a search before giving up.
///
/// Generous, because it is one network round trip to YouTube and a slow office link is not an error —
/// but bounded, because a hung `yt-dlp` would otherwise leave the phone waiting for ever with no way to
/// tell a slow search from a dead one.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(25);

/// Most results we will ever ask for.
///
/// Five is what the UI shows. The cap exists because the count crosses the network: a request for ten
/// thousand results is a request to make the laptop sit in `yt-dlp` for an hour.
const MAX_RESULTS: usize = 10;

/// Longest query we will run.
///
/// Long enough for a full song title with the artist; short enough that nobody can push a novel through
/// it. A search box on a phone does not need more.
const MAX_QUERY: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: String,
    pub title: String,
    pub channel: String,
    /// Seconds, or `None` for a live stream — which genuinely has no duration rather than a zero one.
    pub secs: Option<u32>,
}

impl Hit {
    fn as_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "title": self.title,
            "channel": self.channel,
            "secs": self.secs,
            "url": watch_url(&self.id),
        })
    }
}

/// The watch URL for a video id.
fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// A video id, as YouTube issues them: 11 characters of URL-safe base64.
///
/// Checked rather than trusted because this id becomes part of a URL handed to `xdg-open`. Anything else
/// is refused — an id is not a place where creativity is welcome.
fn valid_video_id(id: &str) -> bool {
    id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Turn one `--print` line into a hit.
///
/// The separator is ` | ` because a title may contain a pipe (the measured results include
/// "Jogi Ji Dheere Dheere | Holi Song With Lyrics") but will not contain that exact spacing at the
/// front — so the first three splits are taken from the left and the remainder is all title. Splitting
/// from the right, or on a bare pipe, would truncate real titles.
fn parse_line(line: &str) -> Option<Hit> {
    let mut parts = line.splitn(4, " | ");
    let id = parts.next()?.trim().to_string();
    let dur = parts.next()?.trim();
    let channel = parts.next()?.trim().to_string();
    let title = parts.next()?.trim().to_string();
    if !valid_video_id(&id) || title.is_empty() {
        return None;
    }
    Some(Hit {
        id,
        title,
        channel,
        // yt-dlp prints "NA" for a live stream, and a float otherwise.
        secs: dur.parse::<f64>().ok().map(|s| s.round() as u32),
    })
}

pub struct WatchPlugin {
    peers: Arc<Sessions>,
    /// Set after construction, because this plugin is built before `DeskMediaPlugin` is. A
    /// `OnceLock` rather than a constructor argument so the ordering in `main.rs` does not have to
    /// change, and so a build that never attaches it degrades to `xdg-open` instead of failing.
    deskmedia: std::sync::OnceLock<Arc<crate::plugin::deskmedia::DeskMediaPlugin>>,
    /// Pause whatever is already playing before starting something new.
    ///
    /// On by default: the user asked for "playing one pauses others", and two things playing at once
    /// through the same speakers is never what anyone meant by pressing play.
    solo: std::sync::atomic::AtomicBool,
    searches: std::sync::atomic::AtomicU64,
    opened: std::sync::atomic::AtomicU64,
}

impl WatchPlugin {
    pub fn new(peers: Arc<Sessions>) -> Self {
        Self {
            peers,
            deskmedia: std::sync::OnceLock::new(),
            solo: std::sync::atomic::AtomicBool::new(true),
            searches: std::sync::atomic::AtomicU64::new(0),
            opened: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn solo(&self) -> bool {
        self.solo.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_solo(&self, on: bool) {
        self.solo.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Run the search. Returns the hits in the order YouTube ranked them.
    pub async fn search(&self, query: &str, want: usize) -> Result<Vec<Hit>, String> {
        let q = query.trim();
        if q.is_empty() {
            return Err("nothing to search for".into());
        }
        if q.chars().count() > MAX_QUERY {
            return Err(format!("that query is longer than {MAX_QUERY} characters"));
        }
        // Control characters cannot appear in anything a person typed into a search box, and they are how
        // a value smuggles a newline past a line-oriented parser — which is exactly what this is.
        if q.chars().any(|c| c.is_control()) {
            return Err("the query contains control characters".into());
        }
        let n = want.clamp(1, MAX_RESULTS);

        self.searches.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let out = tokio::time::timeout(
            SEARCH_TIMEOUT,
            tokio::process::Command::new("yt-dlp")
                .arg(format!("ytsearch{n}:{q}"))
                .arg("--flat-playlist")
                .arg("--skip-download")
                .arg("--no-warnings")
                .arg("--print")
                .arg("%(id)s | %(duration)s | %(channel)s | %(title)s")
                .output(),
        )
        .await
        .map_err(|_| {
            format!("the search took longer than {}s and was given up on", SEARCH_TIMEOUT.as_secs())
        })?
        .map_err(|e| match e.kind() {
            // Named specifically: "no such file" for a missing tool reads as a missing *video* here.
            std::io::ErrorKind::NotFound => "yt-dlp is not installed on the laptop".to_string(),
            _ => format!("could not run yt-dlp: {e}"),
        })?;

        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr);
            let last = why.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no reason given");
            return Err(format!("the search failed — {}", last.trim()));
        }

        let hits: Vec<Hit> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(parse_line)
            .collect();
        if hits.is_empty() {
            return Err(format!("nothing found for “{q}”"));
        }
        Ok(hits)
    }

    /// Hand this plugin the desk-media plugin, which owns the channel to the browser extension.
    ///
    /// Idempotent and ignores a second call: there is exactly one of each of these, and a silent
    /// no-op is better than a panic on a path that only runs at startup.
    pub fn attach_deskmedia(&self, dm: Arc<crate::plugin::deskmedia::DeskMediaPlugin>) {
        let _ = self.deskmedia.set(dm);
    }

    /// Whether a `same_tab` request can actually be honoured right now, and why not if it cannot.
    ///
    /// Answered before anything is opened so the reply can be truthful in the same breath as the act.
    pub fn same_tab_ready(&self) -> Result<String, String> {
        let dm = self
            .deskmedia
            .get()
            .ok_or("this build has no browser channel")?;
        dm.browser_present()
            .ok_or_else(|| "the Orbit browser extension is not reporting".to_string())
    }

    /// Open a video, pausing anything already playing first.
    ///
    /// With `same_tab` the extension is asked to point the tab it owns at the URL. Without it — or when
    /// the extension is not reporting — `xdg-open` opens a new one. Which of the two happened is in the
    /// return value's second field, because "it opened somewhere" is not an answer to "did you reuse the
    /// tab". Returns the URL and whether the tab was reused.
    pub async fn play_where(&self, id: &str, same_tab: bool) -> Result<(String, bool), String> {
        if !valid_video_id(id) {
            return Err("that is not a YouTube video id".into());
        }
        let url = watch_url(id);
        // Belt and braces: the URL is built from a validated id, and it still goes through the same guard
        // every other opened link does. A second check costs nothing and cannot go stale.
        super::links::safe_to_open(&url)?;

        if self.solo() {
            // Best effort, and deliberately not fatal. Failing to pause the old thing is a worse
            // experience than two players, but it is not a reason to refuse to start the new one.
            if let Err(e) = crate::plugin::watch::pause_all_players().await {
                tracing::debug!("could not pause the running players first: {e}");
            }
        }

        // Tried first when asked for, and never silently: a failure here falls through to `xdg-open`
        // with the reply saying a new tab was opened, rather than reporting success at reusing a tab
        // that does not exist.
        if same_tab {
            match self.deskmedia.get().map(|dm| dm.queue_navigate(&url)) {
                Some(Ok(browser)) => {
                    self.opened.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    tracing::info!(%url, %browser, "asked the extension to reuse its tab");
                    return Ok((url, true));
                }
                Some(Err(e)) => tracing::info!("same tab not possible ({e}); opening a new one"),
                None => tracing::debug!("no browser channel; opening a new tab"),
            }
        }

        let status = tokio::process::Command::new("xdg-open")
            .arg(&url)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map_err(|e| format!("cannot run xdg-open: {e}"))?;
        if !status.success() {
            return Err(format!("xdg-open refused the URL (exit {:?})", status.code()));
        }
        self.opened.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tracing::info!(%url, same_tab_requested = same_tab, "opened a video in a new tab");
        Ok((url, false))
    }

    /// The old shape, kept because two callers only want the URL.
    pub async fn play(&self, id: &str, same_tab: bool) -> Result<String, String> {
        self.play_where(id, same_tab).await.map(|(url, _)| url)
    }

    pub fn stats(&self) -> serde_json::Value {
        use std::sync::atomic::Ordering::Relaxed;
        serde_json::json!({
            "searches": self.searches.load(Relaxed),
            "opened": self.opened.load(Relaxed),
            "solo": self.solo(),
            "same_tab": match self.same_tab_ready() {
                Ok(browser) => format!("available via the {browser} extension"),
                Err(why) => format!("a new tab will be opened — {why}"),
            },
        })
    }
}

/// Pause every MPRIS player that is currently playing.
///
/// Talks to the session bus directly rather than going through `DeskMediaPlugin`, so that this module
/// does not need a handle to it — and because "pause everything" is a coarser act than anything that
/// plugin exposes, which is all per-player by design.
async fn pause_all_players() -> Result<usize, String> {
    let conn = zbus::Connection::session()
        .await
        .map_err(|e| format!("no session bus: {e}"))?;
    let proxy = zbus::fdo::DBusProxy::new(&conn)
        .await
        .map_err(|e| format!("cannot reach the bus: {e}"))?;
    let names = proxy.list_names().await.map_err(|e| format!("cannot list names: {e}"))?;

    let mut paused = 0usize;
    for name in names {
        let n = name.as_str();
        if !n.starts_with("org.mpris.MediaPlayer2.") {
            continue;
        }
        // Only the ones actually playing. Pausing a paused player is harmless but it would also count
        // toward the total and make the log claim more than happened.
        let player = match zbus::Proxy::new(
            &conn,
            n,
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
        )
        .await
        {
            Ok(p) => p,
            Err(_) => continue,
        };
        let status: Result<String, _> = player.get_property("PlaybackStatus").await;
        if status.as_deref() != Ok("Playing") {
            continue;
        }
        if player.call_method("Pause", &()).await.is_ok() {
            paused += 1;
        }
    }
    Ok(paused)
}

#[async_trait::async_trait]
impl Plugin for WatchPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "watch",
            display_name: "Search and play",
            description: "Say what you want to hear from the phone and the laptop finds it and plays \
                          it. Searching runs on the laptop with yt-dlp, so there is no API key and no \
                          account involved, and the results are the search page's own — promoted slots \
                          never appear. Once it is playing it is an ordinary media player.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        PluginCost {
            // Nothing until someone searches. A query and five results is well under a kilobyte; the
            // video itself is the browser's traffic on the laptop, not the phone's, which is the whole
            // point of searching on the laptop rather than the phone.
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 4 * 1024,
            laptop_rss_bytes: 8 * 1024,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Checked by running it, not by looking for the file: a `yt-dlp` on PATH that cannot execute
        // (a broken pip install, a wrong interpreter) would pass an existence check and fail every
        // search, which is the confusing failure rather than the honest one.
        match tokio::process::Command::new("yt-dlp").arg("--version").output().await {
            Ok(out) if out.status.success() => {
                let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
                tracing::debug!(version = %v, "yt-dlp is available");
                PluginState::Ready
            }
            Ok(_) => PluginState::Unavailable {
                reason: "yt-dlp is installed but would not report its version, so searching would \
                         fail. Try running `yt-dlp --version` on the laptop."
                    .into(),
            },
            Err(_) => PluginState::Unavailable {
                reason: "yt-dlp is not installed on the laptop. Without it there is nothing to search \
                         with — install it and search-and-play starts working with no other change."
                    .into(),
            },
        }
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("");
        match op {
            "search" => {
                let q = body.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let n = body.get("count").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
                let reply = match self.search(q, n).await {
                    Ok(hits) => serde_json::json!({
                        "op": "results",
                        "query": q,
                        "hits": hits.iter().map(Hit::as_json).collect::<Vec<_>>(),
                    }),
                    Err(e) => serde_json::json!({ "op": "results", "query": q, "error": e }),
                };
                self.send(reply).await;
            }
            "play" => {
                let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let same_tab = body.get("sameTab").and_then(|v| v.as_bool()).unwrap_or(false);
                let reply = match self.play_where(id, same_tab).await {
                    Ok((url, reused)) => serde_json::json!({
                        "op": "playing", "ok": true, "url": url,
                        // The actual outcome, not the request echoed back. The phone draws a
                        // different thing for "reused your tab" and "opened a new one", and it can
                        // only be right if this field is measured rather than assumed.
                        "sameTabHonoured": reused,
                    }),
                    Err(e) => serde_json::json!({ "op": "playing", "ok": false, "error": e }),
                };
                self.send(reply).await;
            }
            "solo" => {
                if let Some(on) = body.get("on").and_then(|v| v.as_bool()) {
                    self.set_solo(on);
                    tracing::info!(on, "one-plays-at-a-time changed");
                }
                self.send(serde_json::json!({ "op": "state", "solo": self.solo() })).await;
            }
            "get" => self.send(serde_json::json!({ "op": "state", "solo": self.solo() })).await,
            other => tracing::debug!("watch: ignoring op '{other}'"),
        }
    }
}

impl WatchPlugin {
    async fn send(&self, body: serde_json::Value) {
        self.peers
            .broadcast(crate::protocol::Packet::Plugin { plugin: "watch".into(), body })
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The measured output shape, kept as a fixture so a yt-dlp format change fails here rather than
    /// silently returning nothing on the phone.
    const REAL: &str = "\
D7j5ugRDXfQ | 481.0 | Bollywood Classics | जोगी जी धीरे धीरे-हेमलता हिट साँग
rVZBikvB0Is | 205.0 | Saregama Hum Bhojpuri | Jogi Ji Dheere Dheere - Upbeat
sTwElepBjMg | 479.0 | Rajshri | Jogi Ji Dheere Dheere | Holi Song With Lyrics | Nadi
";

    #[test]
    fn the_measured_output_parses() {
        let hits: Vec<Hit> = REAL.lines().filter_map(parse_line).collect();
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].id, "D7j5ugRDXfQ");
        assert_eq!(hits[1].secs, Some(205));
        assert_eq!(hits[1].channel, "Saregama Hum Bhojpuri");
    }

    /// The third measured result contains a pipe inside its title, which is why the split takes only
    /// three fields from the left and keeps the rest.
    #[test]
    fn a_pipe_inside_a_title_is_not_a_field_separator() {
        let h = parse_line("sTwElepBjMg | 479.0 | Rajshri | Jogi Ji Dheere Dheere | Holi Song")
            .expect("should parse");
        assert_eq!(h.channel, "Rajshri");
        assert_eq!(h.title, "Jogi Ji Dheere Dheere | Holi Song");
    }

    #[test]
    fn a_live_stream_has_no_duration_rather_than_a_zero_one() {
        let h = parse_line("abcdefghijk | NA | Some Channel | 24/7 lo-fi").expect("should parse");
        assert_eq!(h.secs, None);
    }

    #[test]
    fn only_real_video_ids_are_accepted() {
        assert!(valid_video_id("D7j5ugRDXfQ"));
        assert!(valid_video_id("-_aaaaaaaaa"));
        // Too short, too long, and the two that would matter if this were sloppy.
        assert!(!valid_video_id("short"));
        assert!(!valid_video_id("D7j5ugRDXfQx"));
        assert!(!valid_video_id("../../etc/pa"));
        assert!(!valid_video_id("a&&reboot;aa"));
    }

    #[test]
    fn a_line_with_a_bad_id_is_dropped_rather_than_trusted() {
        assert!(parse_line("not-an-id | 100.0 | Chan | Title").is_none());
    }

    #[tokio::test]
    async fn an_empty_query_is_refused_before_anything_runs() {
        let p = WatchPlugin::new(Arc::new(Sessions::default()));
        assert!(p.search("   ", 5).await.is_err());
    }

    #[tokio::test]
    async fn a_query_of_control_characters_is_refused() {
        let p = WatchPlugin::new(Arc::new(Sessions::default()));
        let err = p.search("song\nname", 5).await.unwrap_err();
        assert!(err.contains("control characters"), "{err}");
    }

    #[tokio::test]
    async fn playing_a_bogus_id_never_reaches_xdg_open() {
        let p = WatchPlugin::new(Arc::new(Sessions::default()));
        assert!(p.play("; rm -rf /", false).await.is_err());
    }
}
