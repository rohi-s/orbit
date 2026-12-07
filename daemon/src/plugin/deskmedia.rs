//! The laptop's own media players, controllable from the phone.
//!
//! ## Two sources, and why both
//!
//! **MPRIS is the base and is not going anywhere.** It is the only source for VLC, mpv, Spotify and
//! anything else with a D-Bus player, it needs no install, and it works.
//!
//! **A browser extension augments it**, because measured against this laptop's live Firefox session with
//! a YouTube video playing, Firefox's MPRIS implementation is nearly empty:
//!
//! ```text
//! Metadata:  mpris:trackid, xesam:title, xesam:album, xesam:artist, xesam:url
//!            ^ no mpris:length, no mpris:artUrl
//! Position = 0          <- while PlaybackStatus is "Playing"
//! CanSeek  = true       <- claims seekability while withholding the position
//! ```
//!
//! So the phone's media card had a title, no progress bar (a bar with no duration has no proportion to
//! draw), no artwork, and a playhead pinned at zero. Every field it needed already exists on
//! [`DeskPlayer`] and the phone already renders each one when it is non-null — they were *starved, not
//! missing*. One data source therefore lights up four things at once: the timeline, the album art,
//! per-tab players and per-tab volume.
//!
//! And there is one thing only the extension can do at all: **MPRIS exposes one instance per browser
//! process, not per tab.** Three tabs playing is one controller. Per-tab players are impossible without
//! it. See `browser/README.md`.
//!
//! ### How the two are merged — [`DeskMediaPlugin::refresh`]
//!
//! Per *browser*, not per field, and only while the extension is actually reporting:
//!
//! * A browser that has live tab reports has its own MPRIS entry **superseded** by those tabs. One
//!   Firefox controller becomes one controller per playing tab, each with a real playhead.
//! * Every other MPRIS player is untouched.
//! * When the extension stops reporting — not installed, browser closed, host crashed — the tab set
//!   expires after [`BROWSER_TTL`] and the browser's MPRIS entry comes back on its own. Degrading to
//!   the old behaviour is the failure mode, not losing the player.
//!
//! `next`/`previous` are the one thing routed the other way, to MPRIS, deliberately — see
//! [`DeskMediaPlugin::browser_command`].
//!
//! ## Position is sent as a pair, not polled
//!
//! Exactly as the phone's media plugin does: `(position_us, position_at)` so a progress bar can be
//! extrapolated rather than refreshed thirty times a second. A moving progress bar therefore costs nothing.
//!
//! ## Nothing is guessed about what a player can do
//!
//! `CanPause`, `CanGoNext` and `CanSeek` are reported as the player states them. A phone offering a seek
//! bar for a live stream that cannot seek is worse than one that does not.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// How long to wait for a burst of MPRIS signals to settle before sending one update.
const DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(400);

/// The same, for a seek. Much shorter: the phone is holding a slider that needs an answer, and dragging
/// emits a burst where only the final position matters.
const SEEK_SETTLE: std::time::Duration = std::time::Duration::from_millis(80);

/// How many steps a volume ramp is cut into. Twelve over ~360 ms is smooth to the ear and is 12
/// `wpctl` calls, which is cheap enough to do on a ringing phone.
const RAMP_STEPS: usize = 12;

/// The levels a ramp passes through, ending exactly on `to`.
///
/// Exact on the last point rather than accumulated: adding a step size twelve times leaves the final
/// level a rounding error away from the target, and for a duck's *restore* that error is permanent —
/// the volume never quite comes back to where it was.
/// Parse one `wpctl get-volume` line into a level and a mute flag.
///
/// Split out from [`DeskMediaPlugin::master_volume`] only so the clamp below can be tested without a
/// running PipeWire.
///
/// ## The level is a fraction of 100%, and is clamped to it
///
/// `wpctl`'s number is the sink's volume over PipeWire's unity of 65536 — measured on this laptop, every
/// level from 0.00 to 1.00 written with `set-volume` read back identically, and `pactl` agreed to the
/// percent at each one (0.55 → `36045 / 55%`, and 36045/65536 = 0.5500). So the fraction on the wire is
/// the percentage, and 1.0 is 100%.
///
/// It can legitimately read *above* 1.0. GNOME's `allow-volume-above-100-percent` extends its own slider
/// to 150%, which is software amplification past unity, and anything driving the sink that way leaves
/// `wpctl` reporting e.g. `Volume: 1.50`.
///
/// That is clamped to 1.0 here, deliberately, rather than passed on or rescaled:
///
/// * **Not passed on.** The protocol's `master_volume` is a 0.0–1.0 fraction, and every consumer of it
///   would otherwise have to clamp defensively or misbehave. The phone's volume panel would round 1.5 to
///   past the end of its own step scale, and its in-app slider would be handed a value outside its range
///   and then never agree with the level it had just asked for.
/// * **Not rescaled to the extended range.** Making 1.0 mean 150% would silently change what a `1.0` sent
///   by an existing client does — and it would put "amplify past unity", which distorts, at the top of a
///   slider that today means "as loud as the hardware goes".
///
/// So above-100% is *not representable* on this link. The cost is that the phone shows 100% for anything
/// louder, and moving the phone's slider brings the laptop back down into the representable range. Both
/// are better than a number that means one thing at one end of the link.
fn parse_master_volume(text: &str) -> Option<(f64, bool)> {
    // "Volume: 0.42" or "Volume: 0.00 [MUTED]".
    //
    // The `Volume:` prefix is required rather than assumed. Taking the second whitespace-separated token
    // on its own reads a level out of any line that happens to have a number there — `wpctl`'s own
    // "Node 50 not found" parses as 50.0, which clamps to a confident, wrong 100%. A line that is not a
    // volume reading has to be no reading at all.
    let rest = text.trim_start().strip_prefix("Volume:")?;
    let level: f64 = rest.split_whitespace().next().and_then(|v| v.parse().ok())?;
    if !level.is_finite() {
        return None;
    }
    Some((level.clamp(0.0, 1.0), text.contains("MUTED")))
}

fn ramp_points(from: f64, to: f64, steps: usize) -> Vec<f64> {
    let steps = steps.max(1);
    (1..=steps)
        .map(|i| {
            if i == steps {
                to
            } else {
                from + (to - from) * (i as f64 / steps as f64)
            }
        })
        .collect()
}

/// Where the volume-keys choice is remembered. Config, next to `ambient.json` and `input.json`, which
/// are the same kind of thing: an opt-in the user gave once and should not have to give again.
fn volume_keys_pref_path() -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        })
        .join("orbit/volumekeys.json")
}

fn remember_volume_keys(on: bool) {
    let p = volume_keys_pref_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Temp file plus rename, as the other prefs do: a crash mid-write must not leave a file that
    // parses as the opposite of what was asked for.
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::json!({"enabled": on}).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// The remembered choice, or `None` if it was never made.
pub fn recall_volume_keys() -> Option<bool> {
    let text = std::fs::read_to_string(volume_keys_pref_path()).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get("enabled")?.as_bool()
}

const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";

/// Cover art for a track, as a URL.
///
/// A URL and not bytes: the phone's image loader caches and scales far better than anything invented
/// here, and on Wi-Fi the fetch does not cross the phone↔laptop link at all. Over USB tethering it is
/// the same bytes either way, so nothing is lost by the simpler choice.
///
/// Two sources, in order of trust:
///
/// 1. **`mpris:artUrl`**, when the player provides it. Chromium and every native player do.
/// 2. **Derived from `xesam:url`** for YouTube. This exists because **Firefox publishes no `mpris:artUrl`
///    whatsoever** — checked against the live session, whose metadata carries only `trackid`, `title`,
///    `album`, `artist` and `url`. Firefox is this laptop's browser, so without the derivation the media
///    card has a title over blank space in exactly the case that matters.
///
/// `hqdefault` at roughly 23 kB, rather than `maxresdefault` at 205 kB, because this fills a card on a
/// phone and the user asked that their phone's network not be spent carelessly. `mqdefault` would be
/// 15 kB but is visibly soft at card size.
///
/// A `file://` artUrl is passed through unchanged even though the phone cannot open it. Suppressing it
/// would mean claiming there is no art when there is; the phone simply fails to load one image, whereas a
/// silent drop here would send someone reading this code looking for a bug in the wrong process.
fn artwork(art_url: Option<&str>, page_url: Option<&str>) -> Option<String> {
    if let Some(art) = art_url.filter(|s| !s.is_empty()) {
        return Some(art.to_string());
    }
    let id = youtube_id(page_url?)?;
    Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"))
}

/// The eleven-character video id in a YouTube watch URL, or nothing.
///
/// Deliberately strict about both the host and the id's shape: this string is interpolated into a URL the
/// phone will fetch, so anything that is not recognisably a video id must produce `None` rather than a
/// plausible-looking URL. The same character set is enforced in `plugin::watch`.
fn youtube_id(page_url: &str) -> Option<&str> {
    let rest = page_url
        .strip_prefix("https://")
        .or_else(|| page_url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let id = match host.trim_start_matches("www.") {
        // `youtu.be/<id>`, where the id is the whole first path segment.
        "youtu.be" => path.split(['?', '&', '#']).next()?,
        // `youtube.com/watch?v=<id>`, where `v` need not be the first parameter.
        "youtube.com" | "m.youtube.com" | "music.youtube.com" => path
            .split_once('?')
            .map(|(_, q)| q)?
            .split('&')
            .find_map(|kv| kv.strip_prefix("v="))?,
        _ => return None,
    };
    (id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .then_some(id)
}

// ── the browser extension's side ────────────────────────────────────────────────────────────────

/// How long a browser's tab set is believed after the last report.
///
/// The extension heartbeats every ~25 s (`browser/src/background.js`), so this is three missed
/// heartbeats. Long enough that a slow moment or a restarting background page does not make players
/// flicker in and out on the phone; short enough that a crashed browser does not leave a phantom
/// remote for a video that stopped a minute ago.
///
/// When it expires the browser's own MPRIS entry comes back, so the failure mode is the old, narrower
/// media card — not a missing player.
pub const BROWSER_TTL: std::time::Duration = std::time::Duration::from_secs(90);

/// Refused above this many tabs in one report.
///
/// Refused rather than truncated: silently dropping the 33rd tab would hide a player with no way to
/// tell why. Nobody has 32 tabs playing media, so hitting this is a bug or a hostile caller, and both
/// deserve an error rather than a partial success.
const MAX_BROWSER_TABS: usize = 32;

/// Titles and URLs are capped here before they are stored. A page controls its own `<title>`, and this
/// string ends up on a phone's lock screen and in the daemon's snapshot.
const MAX_TEXT_BYTES: usize = 512;

/// The longest position or length accepted, in microseconds. Same bound as [`DeskMediaPlugin::seek_to`]
/// uses, for the same reason: nothing plays for a day, and an unbounded microsecond count multiplied
/// anywhere downstream overflows.
const MAX_MEDIA_US: i64 = 24 * 3600 * 1_000_000;

/// The browsers the extension may claim to be.
///
/// An allowlist and not free text, because this value decides *which MPRIS entry gets superseded*. A
/// typo that we accepted would supersede nothing and leave the tab players sitting alongside the
/// browser's own MPRIS player — two remotes for one video, with no clue as to why.
const BROWSER_KINDS: &[&str] = &["firefox", "chromium"];

/// One media element in one browser tab, as the extension reports it.
///
/// This is the payload of `POST /browser/media`. Every field here is something Firefox's MPRIS
/// implementation either withholds (`length_us`, `position_us`, `art`) or cannot express at all
/// (`tab_id`, and therefore a per-tab `volume`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BrowserTab {
    /// `firefox` or `chromium`. One of [`BROWSER_KINDS`].
    pub browser: String,
    /// The browser's own tab id. Stable for the life of the tab, which is what makes a per-tab remote
    /// addressable at all.
    pub tab_id: i64,
    /// The page URL, `http`/`https` only. Kept because it is what [`artwork`] derives cover art from
    /// when the page's own media session offers none.
    #[serde(default)]
    pub url: Option<String>,
    /// Host, for naming the player something a person recognises — "Firefox · youtube.com".
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub art: Option<String>,
    /// `Playing`, `Paused` or `Stopped`, spelled as MPRIS spells it so nothing downstream has to
    /// translate between two vocabularies for the same three states.
    pub status: String,
    /// `video.currentTime`, in microseconds. A real number, which is the whole point.
    #[serde(default)]
    pub position_us: i64,
    /// `video.duration`, in microseconds, or 0 when the page has not said yet — a live stream, or
    /// metadata that has not loaded. 0 means unknown, exactly as it does for MPRIS.
    #[serde(default)]
    pub length_us: i64,
    /// `video.volume`, 0.0–1.0. **This is the thing MPRIS cannot do**: its volume is per browser
    /// process, so turning one tab down turns all of them down.
    #[serde(default)]
    pub volume: Option<f64>,
    #[serde(default)]
    pub muted: bool,
    /// `video.seekable` has a range, and the duration is known. Reported, never assumed — Firefox's
    /// MPRIS claims `CanSeek: true` for everything, which is how a live stream ended up with a seek bar.
    #[serde(default)]
    pub can_seek: bool,
}

/// Cut a string to at most `MAX_TEXT_BYTES`, on a character boundary.
///
/// Truncated rather than refused, unlike the tab count: a very long `<title>` is ordinary web content,
/// not a sign of anything wrong, and losing the player over it would be a worse answer than a clipped
/// title. `floor_char_boundary` by hand because it is still unstable.
fn clip(s: &str) -> String {
    if s.len() <= MAX_TEXT_BYTES {
        return s.to_string();
    }
    let mut end = MAX_TEXT_BYTES;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// A non-empty, clipped string from a JSON field, or `None`.
fn opt_text(v: Option<&serde_json::Value>) -> Option<String> {
    let s = v?.as_str()?.trim();
    (!s.is_empty()).then(|| clip(s))
}

/// A `http`/`https` URL from a JSON field, or `None`.
///
/// Scheme-checked on the way in, in one place. This string is handed to the phone and is fed to
/// [`artwork`], and `javascript:`, `data:` and `file:` URLs have no business in either. Doing it here
/// rather than at each use means a new consumer cannot forget.
fn opt_web_url(v: Option<&serde_json::Value>) -> Option<String> {
    let s = opt_text(v)?;
    (s.starts_with("https://") || s.starts_with("http://")).then_some(s)
}

/// Parse one `POST /browser/media` body.
///
/// Strict on purpose. This is a new client of an API that also drives mains relays, so the parse is an
/// allowlist: known keys, bounded strings, clamped numbers, and a refusal for anything that would make
/// the merge in [`DeskMediaPlugin::refresh`] behave in a way nobody could explain.
///
/// Returns the browser kind and its **complete** tab set — a report replaces everything previously known
/// about that browser, so a tab that closed disappears without needing its own message.
pub fn parse_browser_report(body: &str) -> Result<(String, Vec<BrowserTab>), String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("that is not JSON: {e}"))?;
    let browser = v
        .get("browser")
        .and_then(|b| b.as_str())
        .map(|b| b.trim().to_lowercase())
        .ok_or("need a \"browser\" field")?;
    if !BROWSER_KINDS.contains(&browser.as_str()) {
        return Err(format!(
            "unknown browser '{browser}' — expected one of {}",
            BROWSER_KINDS.join(", ")
        ));
    }
    let tabs = v
        .get("tabs")
        .and_then(|t| t.as_array())
        .ok_or("need a \"tabs\" array (send an empty one to say nothing is playing)")?;
    if tabs.len() > MAX_BROWSER_TABS {
        return Err(format!(
            "{} tabs is more than the {MAX_BROWSER_TABS} this accepts",
            tabs.len()
        ));
    }

    let mut out: Vec<BrowserTab> = Vec::with_capacity(tabs.len());
    for t in tabs {
        let tab_id = t
            .get("tab_id")
            .and_then(|i| i.as_i64())
            .ok_or("every tab needs an integer \"tab_id\"")?;
        // Duplicates are refused rather than deduplicated. Two tabs with one id become two players
        // with one player id, and `resolve` would then call every command to either of them
        // ambiguous — permanently, and for a reason the user could not possibly guess.
        if out.iter().any(|p| p.tab_id == tab_id) {
            return Err(format!("tab_id {tab_id} appears twice in one report"));
        }
        let status = match t.get("status").and_then(|s| s.as_str()).unwrap_or("") {
            "Playing" => "Playing",
            "Paused" => "Paused",
            "Stopped" => "Stopped",
            other => {
                return Err(format!(
                    "tab {tab_id} has status '{other}' — expected Playing, Paused or Stopped"
                ))
            }
        };
        // Clamped, not refused. `video.currentTime` is legitimately NaN before metadata loads and the
        // extension sends 0 for that, but a clamp here means no arithmetic downstream can be handed a
        // negative or absurd microsecond count whatever arrives.
        let us = |key: &str| -> i64 {
            t.get(key)
                .and_then(|n| n.as_f64())
                .filter(|n| n.is_finite())
                .map(|n| (n as i64).clamp(0, MAX_MEDIA_US))
                .unwrap_or(0)
        };
        let url = opt_web_url(t.get("url"));
        out.push(BrowserTab {
            browser: browser.clone(),
            tab_id,
            site: opt_text(t.get("site")),
            title: opt_text(t.get("title")),
            artist: opt_text(t.get("artist")),
            album: opt_text(t.get("album")),
            // The page's own artwork if it published one, otherwise the same YouTube derivation MPRIS
            // already relies on. Reused rather than reimplemented in JavaScript: it is already tested
            // here, and a URL built in the extension would be a second place for the rule to drift.
            art: artwork(
                opt_web_url(t.get("art")).as_deref(),
                url.as_deref(),
            ),
            url,
            status: status.to_string(),
            position_us: us("position_us"),
            length_us: us("length_us"),
            volume: t
                .get("volume")
                .and_then(|n| n.as_f64())
                .filter(|n| n.is_finite())
                .map(|n| n.clamp(0.0, 1.0)),
            muted: t.get("muted").and_then(|m| m.as_bool()).unwrap_or(false),
            can_seek: t.get("can_seek").and_then(|s| s.as_bool()).unwrap_or(false),
        });
    }
    Ok((browser, out))
}

/// Which browser an MPRIS bus name belongs to, if any.
///
/// Used to decide whose MPRIS entry a live tab set supersedes. The Chromium family shares one entry
/// because they share one extension build and one `chromium` kind — a Brave that the extension is
/// reporting for must have its own MPRIS player superseded too, or the user gets two remotes.
///
/// Matched on the bus name only, case-insensitively, and *after* [`is_phone_proxy`] has already removed
/// the GSConnect-style names — several of which contain a device name that could otherwise contain the
/// word "chrome".
fn mpris_browser_kind(bus_name: &str) -> Option<&'static str> {
    let lower = bus_name.to_lowercase();
    if lower.contains("firefox") {
        return Some("firefox");
    }
    // `chrome` also matches `google-chrome`; `msedge` and `vivaldi` are Chromium too and take the same
    // extension.
    for needle in ["chromium", "chrome", "brave", "msedge", "vivaldi"] {
        if lower.contains(needle) {
            return Some("chromium");
        }
    }
    None
}

/// The name a person recognises, for a browser kind.
fn browser_display(kind: &str) -> &str {
    match kind {
        "firefox" => "Firefox",
        "chromium" => "Chromium",
        other => other,
    }
}

/// The player id for one tab.
///
/// Deliberately **not** shaped like an MPRIS bus name. Every command path in this file builds a
/// `zbus::Proxy` from a player id, so an id that looked like `org.mpris.MediaPlayer2.something` would be
/// dialled on D-Bus and fail obscurely instead of being routed to the extension.
fn tab_player_id(browser: &str, tab_id: i64) -> String {
    format!("browser:{browser}:{tab_id}")
}

/// The inverse of [`tab_player_id`], or `None` for anything that is not a tab.
///
/// This is the fork in every command path: `Some` goes to the extension, `None` goes to D-Bus.
fn parse_tab_player_id(id: &str) -> Option<(String, i64)> {
    let rest = id.strip_prefix("browser:")?;
    let (browser, tab) = rest.split_once(':')?;
    let tab_id: i64 = tab.parse().ok()?;
    BROWSER_KINDS
        .contains(&browser)
        .then(|| (browser.to_string(), tab_id))
}

/// The MPRIS bus name a tab's `next`/`previous` should be sent to, or a reason there is none.
///
/// Split out from [`DeskMediaPlugin::browser_command`] as a pure function so the "no MPRIS player to
/// route through" answer can be tested at all: the tests in this file share the developer's real session
/// bus, where a browser may well be running, so a test that assumed an empty bus passed or failed
/// depending on whether the machine happened to be playing something.
fn skip_route(names: &[String], browser: &str) -> Result<String, String> {
    names
        .iter()
        .find(|n| mpris_browser_kind(n) == Some(browser))
        .cloned()
        .ok_or_else(|| {
            format!(
                "{} publishes no MPRIS player right now, and skipping tracks is routed through it — \
                 see plugin::deskmedia::browser_command",
                browser_display(browser)
            )
        })
}

/// A browser's most recent complete report.
struct BrowserSet {
    tabs: Vec<BrowserTab>,
    /// Unix ms the positions in `tabs` were true — the `position_at` half of the pair the protocol
    /// already carries. Stamped **on receipt** rather than sent by the extension: the hop is loopback
    /// and sub-millisecond, so the daemon's own clock is both accurate and immune to a browser whose
    /// idea of the time is wrong.
    position_at: i64,
    /// For [`BROWSER_TTL`]. Monotonic, so a clock adjustment cannot expire a live set.
    seen: std::time::Instant,
}

/// One control instruction waiting to be collected by the extension.
#[derive(Debug, Clone)]
struct BrowserCommand {
    seq: u64,
    at: std::time::Instant,
    browser: String,
    tab_id: i64,
    action: &'static str,
    /// Milliseconds for `seek`, a 0.0–1.0 level for `volume`, unused otherwise.
    value: f64,
    /// A string payload, for the one command that needs one: `navigate` carries the URL.
    ///
    /// An `Option` rather than an empty string so the field is *absent* from the JSON handed to the
    /// extension for every other command, instead of every pause carrying `text: ""`.
    text: Option<String>,
}

/// How long a queued command is still worth delivering.
///
/// A pause that arrives forty seconds late is not a pause, it is a surprise. If the extension was not
/// there to collect it, the right outcome is that nothing happens.
const BROWSER_COMMAND_TTL: std::time::Duration = std::time::Duration::from_secs(20);

/// Kept so a client that has been away briefly can catch up, bounded so it cannot grow.
const BROWSER_QUEUE_CAP: usize = 64;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeskPlayer {
    /// What a command refers to. Either an MPRIS bus name, or `browser:<kind>:<tab id>` for a tab the
    /// browser extension is reporting — see [`tab_player_id`]. Opaque to the phone either way.
    pub id: String,
    /// Human name, e.g. "Mozilla Firefox".
    #[serde(default)]
    pub identity: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    /// Cover art, as a URL for the phone to fetch rather than bytes on the wire — see [`artwork`].
    #[serde(default)]
    pub art: Option<String>,
    /// Microseconds, as MPRIS reports it.
    #[serde(default)]
    pub position_us: i64,
    /// Unix ms when `position_us` was read, so the phone can extrapolate instead of polling.
    #[serde(default)]
    pub position_at: i64,
    #[serde(default)]
    pub length_us: i64,
    /// 0.0–1.0, or absent when the player does not expose one.
    #[serde(default)]
    pub volume: Option<f64>,
    #[serde(default)]
    pub can_pause: bool,
    #[serde(default)]
    pub can_play: bool,
    #[serde(default)]
    pub can_next: bool,
    #[serde(default)]
    pub can_previous: bool,
    #[serde(default)]
    pub can_seek: bool,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A player's position, anchored to the moment it was last known to be true.
///
/// Needed because some players do not implement the `Position` property at all. Firefox is one: it always
/// answers 0, so Orbit reported a playhead permanently at the start of the track. What it *does* do is
/// emit `Seeked` with the real position — measured: asking for 60 s produced `Seeked(60000381)` while the
/// property still read 0 — and it honours the seek properly.
///
/// So position is tracked from events instead of polled from a property that lies. The anchor advances
/// with wall time while playing and freezes when paused, and the pair `(position_us, position_at)` the
/// protocol already carries lets the phone extrapolate from it without any polling.
#[derive(Debug, Clone)]
struct Anchor {
    /// Microseconds into the track at [`Anchor::at`].
    pos_us: i64,
    /// Monotonic instant the position above was true.
    at: std::time::Instant,
    playing: bool,
    /// Identifies the track, so a change resets the anchor instead of carrying a stale position across.
    track: String,
}

impl Anchor {
    /// Where the playhead is now, extrapolating only while playing.
    fn estimate(&self) -> i64 {
        if self.playing {
            self.pos_us + self.at.elapsed().as_micros() as i64
        } else {
            self.pos_us
        }
    }
}

pub struct DeskMediaPlugin {
    peers: Arc<Sessions>,
    conn: zbus::Connection,
    players: RwLock<Vec<DeskPlayer>>,
    commands: std::sync::atomic::AtomicU64,
    /// MPRIS bus name -> where its playhead is. See [`Anchor`].
    anchors: RwLock<HashMap<String, Anchor>>,
    /// Browser kind -> its most recent complete tab report. Empty until the extension connects, which
    /// is the case every existing test and every laptop without it runs in.
    browser: RwLock<HashMap<String, BrowserSet>>,
    /// Commands waiting for the extension to collect them, newest last.
    queue: std::sync::Mutex<Vec<BrowserCommand>>,
    /// The last sequence number handed out. Monotonic across the daemon's life so a client can say
    /// "everything after N" without the daemon remembering who it is.
    queue_seq: std::sync::atomic::AtomicU64,
    /// The page the user is looking at, as last reported by the extension, and when.
    ///
    /// Held here rather than in a plugin of its own because it arrives on the same report and expires
    /// on the same terms: a browser that stopped reporting is a browser whose "current tab" is a guess.
    active_tab: std::sync::RwLock<Option<(String, Option<String>, std::time::Instant)>>,
    /// Wakes the long-poll in [`Self::take_browser_commands`] the instant something is queued, so a
    /// pause pressed on the phone does not wait out a poll interval.
    queued: tokio::sync::Notify,
}

/// Is this MPRIS name a *proxy for another device* rather than a player on this laptop?
///
/// This has to be excluded or the feature eats itself. GSConnect and KDE Connect publish the phone's
/// own playback as an MPRIS player on the laptop; Orbit then reads it as "a laptop player" and offers
/// it back to the phone as a remote — so the user gets a control surface for the thing they are already
/// holding, routed through the laptop and back. Observed exactly that: `GSConnect.GalaxyA03Orbit`
/// reported `Playing` with the same title as the phone's own player.
///
/// `mpris-proxy` is BlueZ's AVRCP bridge and is the same situation over Bluetooth. Orbit's own name is
/// listed defensively, in case a future version publishes one.
///
/// Matched case-insensitively on the bus name, because the suffix is a device name chosen by the user
/// and only the vendor prefix is predictable.
fn is_phone_proxy(name: &str) -> bool {
    const PROXIES: &[&str] = &["gsconnect", "kdeconnect", "mpris-proxy", "orbit"];
    let lower = name.to_lowercase();
    PROXIES.iter().any(|p| lower.contains(p))
}

impl DeskMediaPlugin {
    pub fn new(peers: Arc<Sessions>, conn: zbus::Connection) -> Self {
        Self {
            peers,
            conn,
            players: RwLock::new(Vec::new()),
            commands: std::sync::atomic::AtomicU64::new(0),
            anchors: RwLock::new(HashMap::new()),
            browser: RwLock::new(HashMap::new()),
            queue: std::sync::Mutex::new(Vec::new()),
            active_tab: std::sync::RwLock::new(None),
            queue_seq: std::sync::atomic::AtomicU64::new(0),
            queued: tokio::sync::Notify::new(),
        }
    }

    /// Every MPRIS player currently on the bus.
    async fn discover(&self) -> Vec<String> {
        let Ok(proxy) = zbus::fdo::DBusProxy::new(&self.conn).await else {
            return Vec::new();
        };
        let Ok(names) = proxy.list_names().await else {
            return Vec::new();
        };
        names
            .into_iter()
            .map(|n| n.to_string())
            .filter(|n| n.starts_with(MPRIS_PREFIX))
            .filter(|n| !is_phone_proxy(n))
            .collect()
    }

    /// Decide the playhead for this player, preferring what the player says and falling back to the
    /// anchor built from its `Seeked` signals.
    ///
    /// A non-zero `Position` is always believed — a well-behaved player is authoritative about itself, and
    /// this keeps VLC, mpv and Spotify on the simple path. Zero is the ambiguous case: it means either
    /// "genuinely at the start" or "I do not implement this property", and the two are indistinguishable
    /// from one read. The anchor settles it: if a `Seeked` has ever been observed for this track, the
    /// player clearly does move and the anchor is the better answer.
    async fn reconcile_position(
        &self,
        name: &str,
        reported_us: i64,
        status: &str,
        track: &str,
        length_us: i64,
    ) -> i64 {
        let playing = status == "Playing";
        let now = std::time::Instant::now();
        // No `.await` anywhere below while this guard is held: it is a std lock, and parking a task with
        // it held would stall every other reader on the same runtime thread.
        let mut anchors = self.anchors.write().unwrap_or_else(|e| e.into_inner());

        // A different track invalidates everything remembered about the old one — but an *empty*
        // remembered track means the anchor came from a `Seeked` signal, which carries a position and no
        // track identity. Adopting the current track there is the whole point; treating it as a mismatch
        // threw away every seek the instant it arrived, which is why the playhead stayed at zero.
        match anchors.get_mut(name) {
            Some(a) if a.track.is_empty() => a.track = track.to_string(),
            Some(a) if a.track != track => {
                anchors.remove(name);
            }
            _ => {}
        }

        if reported_us > 0 {
            anchors.insert(
                name.to_string(),
                Anchor { pos_us: reported_us, at: now, playing, track: track.to_string() },
            );
            return reported_us;
        }

        match anchors.get_mut(name) {
            // First sight of this player. Anchor on whatever it reports — 0 for a player with no
            // `Position` property — so the playhead advances from here instead of being re-reported as 0
            // on every update. Without this the bar reset to the start each time a state was published,
            // because each publish handed Android a fresh "you are at zero" to extrapolate from.
            //
            // If playback was already partway through, this starts the estimate low and it stays low until
            // the first seek corrects it. That is a limit of the player, not of the estimate: Firefox does
            // not expose where it is, so there is nothing better to anchor on.
            None => {
                anchors.insert(
                    name.to_string(),
                    Anchor { pos_us: reported_us, at: now, playing, track: track.to_string() },
                );
                reported_us
            }
            Some(a) => {
                // Re-anchor on the play/pause edge, so paused time is not counted as progress and a
                // resume does not jump forward by however long it sat paused.
                if a.playing != playing {
                    a.pos_us = a.estimate();
                    a.at = now;
                    a.playing = playing;
                }
                let est = a.estimate();
                // Never past the end. A track that finished while nothing was watching would otherwise
                // report a position beyond its own length, which renders as a bar past full.
                if length_us > 0 && est > length_us {
                    length_us
                } else {
                    est
                }
            }
        }
    }

    /// If this message is a `Seeked`, record the playhead it carries.
    ///
    /// Called for every message the watcher sees, including the ones drained during the coalescing window,
    /// because a seek's `Seeked` and `PropertiesChanged` arrive together and either may be second.
    async fn anchor_if_seeked(&self, msg: &zbus::Message) {
        let header = msg.header();
        if header.member().map(|m| m.as_str()) != Some("Seeked") {
            return;
        }
        if !header.path().is_some_and(|p| p.as_str() == MPRIS_PATH) {
            return;
        }
        let Ok(pos_us) = msg.body().deserialize::<i64>() else { return };
        // The signal's sender is a unique name (`:1.42`); the anchor is keyed by the well-known MPRIS
        // name, so it has to be resolved back.
        let Some(sender) = header.sender().map(|s| s.to_string()) else { return };
        if let Some(name) = self.name_for_owner(&sender).await {
            self.note_seek(&name, pos_us).await;
        }
    }

    /// Map a unique bus name back to the MPRIS well-known name that owns it.
    ///
    /// Signals arrive stamped with the sender's unique name, while everything else here is keyed by the
    /// `org.mpris.MediaPlayer2.*` name. Resolved by asking the bus who owns each candidate, which is a few
    /// cheap calls and only happens on a seek.
    async fn name_for_owner(&self, unique: &str) -> Option<String> {
        let dbus = zbus::fdo::DBusProxy::new(&self.conn).await.ok()?;
        for name in self.discover().await {
            if let Ok(owner) = dbus
                .get_name_owner(zbus::names::BusName::try_from(name.as_str()).ok()?)
                .await
            {
                if owner.as_str() == unique {
                    return Some(name);
                }
            }
        }
        None
    }

    /// Record a `Seeked` position for a player, from its own signal.
    async fn note_seek(&self, name: &str, pos_us: i64) {
        let playing = self
            .players()
            .iter()
            .find(|p| p.id == name)
            .map(|p| p.status == "Playing")
            .unwrap_or(true);
        let track = self
            .anchors
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .map(|a| a.track.clone())
            .unwrap_or_default();
        self.anchors
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
            name.to_string(),
            Anchor { pos_us, at: std::time::Instant::now(), playing, track },
        );
        tracing::debug!(%name, pos_ms = pos_us / 1000, "anchored a playhead from Seeked");
    }

    async fn read_player(&self, name: &str) -> Option<DeskPlayer> {
        let player = zbus::Proxy::new(&self.conn, name, MPRIS_PATH, PLAYER_IFACE)
            .await
            .ok()?;
        let root = zbus::Proxy::new(&self.conn, name, MPRIS_PATH, "org.mpris.MediaPlayer2")
            .await
            .ok()?;

        // Read individually rather than with GetAll: one unreadable property on an odd player would
        // otherwise lose the whole entry, and a player with no title is still worth showing.
        let identity: String = root.get_property("Identity").await.unwrap_or_default();
        let status: String = player.get_property("PlaybackStatus").await.unwrap_or_default();
        let position_us: i64 = player.get_property("Position").await.unwrap_or(0);
        let volume: Option<f64> = player.get_property("Volume").await.ok();

        let metadata: HashMap<String, zbus::zvariant::OwnedValue> =
            player.get_property("Metadata").await.unwrap_or_default();
        let text = |key: &str| -> Option<String> {
            metadata
                .get(key)
                .and_then(|v| String::try_from(v.clone()).ok())
                .filter(|s| !s.is_empty())
        };
        // `xesam:artist` is an array of strings, not a string — reading it as a string yields nothing,
        // which is why the artist silently disappeared until this was handled.
        let artist = metadata
            .get("xesam:artist")
            .and_then(|v| Vec::<String>::try_from(v.clone()).ok())
            .and_then(|v| v.first().cloned())
            .filter(|s| !s.is_empty())
            .or_else(|| text("xesam:artist"));
        let length_us = metadata
            .get("mpris:length")
            .and_then(|v| i64::try_from(v.clone()).ok())
            .unwrap_or(0);

        // Track identity, for deciding whether a remembered position still belongs to what is playing.
        // `mpris:trackid` is the right key but Firefox reuses one id for every track, so the title is
        // folded in — without it, skipping to the next song kept the previous song's playhead.
        let track = format!(
            "{}|{}",
            metadata
                .get("mpris:trackid")
                .and_then(|v| zbus::zvariant::ObjectPath::try_from(v.clone()).ok())
                .map(|o| o.as_str().to_string())
                .unwrap_or_default(),
            text("xesam:title").unwrap_or_default()
        );
        let position_us = self
            .reconcile_position(name, position_us, &status, &track, length_us)
            .await;

        Some(DeskPlayer {
            id: name.to_string(),
            identity,
            status,
            title: text("xesam:title"),
            artist,
            album: text("xesam:album"),
            art: artwork(text("mpris:artUrl").as_deref(), text("xesam:url").as_deref()),
            position_us,
            position_at: now_ms(),
            length_us,
            volume,
            can_pause: player.get_property("CanPause").await.unwrap_or(false),
            can_play: player.get_property("CanPlay").await.unwrap_or(false),
            can_next: player.get_property("CanGoNext").await.unwrap_or(false),
            can_previous: player.get_property("CanGoPrevious").await.unwrap_or(false),
            can_seek: player.get_property("CanSeek").await.unwrap_or(false),
        })
    }

    /// Re-read every player and remember the result.
    ///
    /// MPRIS first, then the browser extension's tabs merged over it — see the module docs for why the
    /// merge is per browser rather than per field.
    pub async fn refresh(&self) -> Vec<DeskPlayer> {
        let mut out = Vec::new();
        for name in self.discover().await {
            if let Some(p) = self.read_player(&name).await {
                out.push(p);
            }
        }
        out = self.merge_browser_tabs(out);
        // Playing first, so "the" player is the obvious one when several exist — a paused Spotify should
        // not outrank the video actually running.
        out.sort_by_key(|p| match p.status.as_str() {
            "Playing" => 0,
            "Paused" => 1,
            _ => 2,
        });
        *self.players.write().unwrap_or_else(|e| e.into_inner()) = out.clone();
        out
    }

    /// Replace each reporting browser's single MPRIS entry with one player per tab.
    ///
    /// Split out from [`Self::refresh`] and taking the MPRIS list as an argument so the merge can be
    /// tested without a browser, a D-Bus player or a phone.
    ///
    /// Browsers with no live report are left completely alone, which is the no-extension case and
    /// therefore the case that must stay exactly as it was.
    fn merge_browser_tabs(&self, mpris: Vec<DeskPlayer>) -> Vec<DeskPlayer> {
        let live = self.live_browser_sets();
        if live.is_empty() {
            return mpris;
        }
        let mut out = Vec::with_capacity(mpris.len() + live.values().map(|s| s.0.len()).sum::<usize>());
        for (kind, (tabs, position_at)) in &live {
            // `can_next`/`can_previous` come from the browser's own MPRIS entry, because that is where
            // a next/previous command is going to land — see `browser_command`. Claiming a capability
            // here that the route below cannot honour would put a dead button on the phone.
            let (can_next, can_previous) = mpris
                .iter()
                .find(|p| mpris_browser_kind(&p.id) == Some(kind.as_str()))
                .map(|p| (p.can_next, p.can_previous))
                .unwrap_or((false, false));
            for tab in tabs {
                // Two tabs on one site — two YouTube tabs, which is the ordinary case rather than an
                // exotic one — would otherwise both be called "Firefox · youtube.com", which is a
                // player picker with two identical entries and `resolve` calling every fragment
                // ambiguous. The tab id is appended only when it is actually needed to tell them apart.
                let ambiguous = tabs
                    .iter()
                    .filter(|other| other.site == tab.site)
                    .count()
                    > 1;
                out.push(Self::tab_to_player(
                    tab,
                    *position_at,
                    can_next,
                    can_previous,
                    ambiguous,
                ));
            }
        }
        // Superseded only now that their capabilities have been read off them.
        out.extend(mpris.into_iter().filter(|p| {
            mpris_browser_kind(&p.id).is_none_or(|k| !live.contains_key(k))
        }));
        out
    }

    /// One tab as a player the phone already knows how to render.
    fn tab_to_player(
        tab: &BrowserTab,
        position_at: i64,
        can_next: bool,
        can_previous: bool,
        ambiguous: bool,
    ) -> DeskPlayer {
        let where_from = tab
            .site
            .clone()
            .or_else(|| tab.title.clone())
            .unwrap_or_else(|| "tab".into());
        DeskPlayer {
            id: tab_player_id(&tab.browser, tab.tab_id),
            // Per tab, so several playing tabs are told apart at a glance. This is the visible part of
            // the thing MPRIS cannot do at all.
            identity: if ambiguous {
                format!("{} · {} #{}", browser_display(&tab.browser), where_from, tab.tab_id)
            } else {
                format!("{} · {}", browser_display(&tab.browser), where_from)
            },
            status: tab.status.clone(),
            title: tab.title.clone(),
            artist: tab.artist.clone(),
            album: tab.album.clone(),
            art: tab.art.clone(),
            position_us: tab.position_us,
            position_at,
            length_us: tab.length_us,
            // A muted tab is reported as silent rather than as "0.8 but you cannot hear it", and the
            // `volume` command unmutes on the way past — the same choice `set_master_volume` already
            // makes for the sink, for the same reason: a slider that changes a number nobody can hear
            // reads as a broken control.
            volume: tab.volume.map(|v| if tab.muted { 0.0 } else { v }),
            can_pause: tab.status == "Playing",
            can_play: tab.status != "Playing",
            can_next,
            can_previous,
            can_seek: tab.can_seek,
        }
    }

    /// Every browser whose report is still inside [`BROWSER_TTL`].
    ///
    /// **Filters; does not remove.** Reading used to prune, and that quietly broke the sweeper: whichever
    /// read happened first after the TTL elapsed — an `orbitctl snapshot`, a `GET /limitations` — took the
    /// entry away, so the sweeper's next tick found nothing to expire and never pushed the corrected list
    /// to the phone. Observed exactly that: `connected: false` sitting next to a stale tab player.
    ///
    /// So expiry is decided in one place ([`Self::expire_stale_browsers`], called only by the sweeper) and
    /// every reader merely disbelieves a stale set. A reader is immediately correct either way; only the
    /// push needs an owner.
    fn live_browser_sets(&self) -> HashMap<String, (Vec<BrowserTab>, i64)> {
        self.browser
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, s)| s.seen.elapsed() < BROWSER_TTL)
            .map(|(k, s)| (k.clone(), (s.tabs.clone(), s.position_at)))
            .collect()
    }

    /// Drop every browser whose last report is older than [`BROWSER_TTL`]. Returns how many went.
    ///
    /// Called only from [`Self::spawn_browser_sweeper`], so the transition from live to expired happens
    /// exactly once and can be published.
    fn expire_stale_browsers(&self) -> usize {
        let mut sets = self.browser.write().unwrap_or_else(|e| e.into_inner());
        let before = sets.len();
        sets.retain(|kind, set| {
            let fresh = set.seen.elapsed() < BROWSER_TTL;
            if !fresh {
                tracing::info!(
                    browser = %kind,
                    "no report from the browser extension for {}s; falling back to MPRIS for it",
                    BROWSER_TTL.as_secs()
                );
            }
            fresh
        });
        before - sets.len()
    }

    /// Notice an expired tab set on a timer and push the corrected player list.
    ///
    /// A sweeper and not just the check inside [`Self::live_browser_sets`], because expiry has to
    /// *reach the phone*. Pruning on read was not enough: `players` is only rewritten by `refresh`, and
    /// nothing calls that once the browser has stopped reporting — so the daemon knew the tabs were gone
    /// while the phone still showed a remote for a video that had stopped, and `orbitctl snapshot`
    /// disagreed with itself (`connected: false` next to two tab players). Observed exactly that.
    ///
    /// Every third of the TTL, so a set is corrected within ~30s of expiring, and it costs one wake-up
    /// every 30s that does nothing at all unless something actually expired.
    fn spawn_browser_sweeper(self: Arc<Self>) {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(BROWSER_TTL / 3);
            tick.tick().await; // the first tick is immediate; there is nothing to expire yet
            loop {
                tick.tick().await;
                if self.expire_stale_browsers() > 0 {
                    let sent = self.publish().await;
                    tracing::info!(
                        peers = sent,
                        "a browser's tabs expired; pushed the corrected player list"
                    );
                }
            }
        });
    }

    /// Take one complete report from the extension and push the result to the phone.
    ///
    /// Returns how many tabs were stored. The report *replaces* everything known about that browser, so
    /// an empty `tabs` array is the correct way to say "nothing is playing here any more" and needs no
    /// separate message.
    pub async fn ingest_browser(&self, browser: String, tabs: Vec<BrowserTab>) -> usize {
        let n = tabs.len();
        // Compared before storing, so an unchanged heartbeat does not cost a packet on the phone's
        // link. The heartbeat exists to prove the extension is alive, not to re-send what it said last
        // time — and every publish carries the whole player list.
        let unchanged = {
            let mut sets = self.browser.write().unwrap_or_else(|e| e.into_inner());
            let previous = sets.get(&browser);
            let same = previous.is_some_and(|prev| prev.tabs == tabs);
            // Not re-stamped when nothing changed: the position pair must keep pointing at the moment
            // the position was actually read. Re-stamping an unchanged report would tell the phone
            // "you are at 61 s, as of now" every 25 s, and a *paused* tab would then look like it was
            // creeping backwards while a playing one stalled.
            let position_at = match previous {
                Some(prev) if same => prev.position_at,
                _ => now_ms(),
            };
            sets.insert(
                browser.clone(),
                BrowserSet { tabs, position_at, seen: std::time::Instant::now() },
            );
            same
        };
        if unchanged {
            tracing::debug!(browser = %browser, tabs = n, "browser heartbeat, nothing changed");
            // Still refreshed locally, so `orbitctl snapshot` and the next command resolve against the
            // renewed set even with no phone attached.
            self.refresh().await;
            return n;
        }
        let sent = self.publish().await;
        tracing::info!(
            browser = %browser,
            tabs = n,
            peers = sent,
            "browser extension reported its media tabs"
        );
        n
    }

    /// Queue one instruction for the extension and wake whoever is long-polling for it.
    fn queue_browser_command(&self, browser: &str, tab_id: i64, action: &'static str, value: f64) -> u64 {
        self.queue_browser(browser, tab_id, action, value, None)
    }

    /// The general form. Split out rather than adding a fifth argument to every existing call site,
    /// because `None` repeated at a dozen call sites is noise that hides the one place it matters.
    fn queue_browser(
        &self,
        browser: &str,
        tab_id: i64,
        action: &'static str,
        value: f64,
        text: Option<&str>,
    ) -> u64 {
        let seq = self
            .queue_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.push(BrowserCommand {
                seq,
                at: std::time::Instant::now(),
                browser: browser.to_string(),
                tab_id,
                action,
                value,
                text: text.map(str::to_string),
            });
            // Oldest first, so the cap drops history rather than the command just queued.
            let excess = q.len().saturating_sub(BROWSER_QUEUE_CAP);
            q.drain(..excess);
        }
        self.queued.notify_waiters();
        seq
    }

    /// Hand the extension everything queued after `after`, waiting up to `wait` for something to appear.
    ///
    /// A long poll rather than an interval poll. The extension's helper holds one request open; the
    /// instant a command is queued it returns, so a pause pressed on the phone reaches the page in
    /// milliseconds while an idle laptop costs one request every `wait`.
    ///
    /// `after: None` means "I have just connected" and returns the current sequence number with no
    /// commands. Replaying whatever was queued while the browser was closed would pause a video the
    /// moment it was opened, which is worse than losing the command.
    pub async fn take_browser_commands(
        &self,
        after: Option<u64>,
        wait: std::time::Duration,
    ) -> (u64, Vec<serde_json::Value>) {
        let Some(after) = after else {
            return (self.queue_seq.load(std::sync::atomic::Ordering::SeqCst), Vec::new());
        };
        let deadline = std::time::Instant::now() + wait;
        loop {
            // Subscribed *before* the queue is inspected. The other order loses a command queued in
            // between and then waits out the full window for it, which is exactly the stall a long poll
            // is supposed to remove.
            let woken = self.queued.notified();
            let (seq, ready) = {
                let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.retain(|c| c.at.elapsed() < BROWSER_COMMAND_TTL);
                let ready: Vec<serde_json::Value> = q
                    .iter()
                    .filter(|c| c.seq > after)
                    .map(|c| {
                        serde_json::json!({
                            "seq": c.seq,
                            "browser": c.browser,
                            "tab_id": c.tab_id,
                            "action": c.action,
                            "value": c.value,
                            "text": c.text,
                        })
                    })
                    .collect();
                (self.queue_seq.load(std::sync::atomic::Ordering::SeqCst), ready)
            };
            if !ready.is_empty() {
                return (seq, ready);
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() || tokio::time::timeout(left, woken).await.is_err() {
                return (seq, Vec::new());
            }
        }
    }

    /// Record the page the user is looking at.
    pub fn set_active_tab(&self, url: String, title: Option<String>) {
        *self.active_tab.write().unwrap_or_else(|e| e.into_inner()) =
            Some((url, title, std::time::Instant::now()));
    }

    /// The page the user is looking at, if the report is still fresh.
    ///
    /// Expires on [`BROWSER_TTL`] like the media sets, and for the same reason: a browser that stopped
    /// reporting has a "current tab" that is a guess, and sending a guess to somebody's phone is worse
    /// than saying the browser is not there.
    pub fn active_tab(&self) -> Option<(String, Option<String>)> {
        let g = self.active_tab.read().unwrap_or_else(|e| e.into_inner());
        match &*g {
            Some((u, t, at)) if at.elapsed() < BROWSER_TTL => Some((u.clone(), t.clone())),
            _ => None,
        }
    }

    /// Which browser's extension has reported recently, if any.
    ///
    /// This is the difference between queueing a command and pretending. A `navigate` sitting in the
    /// queue with nothing polling for it is not a tab that will be reused — it is silence, and the
    /// caller needs to know so it can fall back to opening a new window and *say* that it did.
    ///
    /// Liveness, not tab count: a browser with no media playing still reports, and is still able to
    /// navigate a tab.
    pub fn browser_present(&self) -> Option<String> {
        self.browser
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(_, s)| s.seen.elapsed() < BROWSER_TTL)
            .map(|(k, _)| k.clone())
    }

    /// Ask the extension to point the tab Orbit owns at `url`.
    ///
    /// `tab_id` is 0 and that is meaningful: the daemon does not know which tab is Orbit's, and should
    /// not — the extension is the only thing that can watch a tab close and forget it. So the daemon
    /// names the *intent* and the extension resolves it, creating a tab the first time and reusing it
    /// afterwards.
    pub fn queue_navigate(&self, url: &str) -> Result<String, String> {
        let browser = self
            .browser_present()
            .ok_or("the Orbit browser extension is not reporting")?;
        self.queue_browser(&browser, 0, "navigate", 0.0, Some(url));
        Ok(browser)
    }

    /// Route a transport action for a browser tab.
    ///
    /// `play`, `pause`, `toggle` and `stop` go to the extension, which acts on the tab's own
    /// `<video>` — the only place a *specific* tab can be controlled.
    ///
    /// `next` and `previous` go to **MPRIS instead**, and that is deliberate. There is no web API that
    /// tells an extension whether a page registered a `nexttrack` handler, so the alternative was
    /// clicking site-specific buttons out of a hardcoded table of CSS selectors — fragile, and wrong for
    /// every site not in the table. The browser already forwards MPRIS `Next` to the page's media
    /// session and does it correctly. The named limitation, since MPRIS is per process: it lands on
    /// whichever tab the browser considers its active media session, which is usually but not always the
    /// tab asked about. That is the browser's own answer to the question, and it beats a selector table.
    async fn browser_command(
        &self,
        browser: &str,
        tab_id: i64,
        action: &str,
    ) -> Result<String, String> {
        let id = tab_player_id(browser, tab_id);
        match action {
            "next" | "previous" | "prev" => {
                let bus = skip_route(&self.discover().await, browser)?;
                let player = zbus::Proxy::new(&self.conn, bus.clone(), MPRIS_PATH, PLAYER_IFACE)
                    .await
                    .map_err(|e| format!("cannot reach {bus}: {e}"))?;
                let method = if action == "next" { "Next" } else { "Previous" };
                player
                    .call_method(method, &())
                    .await
                    .map_err(|e| format!("{method} failed: {e}"))?;
                self.commands.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::info!(player = %id, action, via = %bus, "browser-tab skip, routed to MPRIS");
                Ok(id)
            }
            "play" | "pause" | "toggle" | "playpause" | "stop" => {
                let queued = match action {
                    "playpause" => "toggle",
                    other => other,
                };
                // Mapped to a `&'static str` rather than stored as an owned string, so the set of
                // actions that can reach the extension is fixed at compile time and nothing arbitrary
                // can be forwarded into the browser.
                let action: &'static str = match queued {
                    "play" => "play",
                    "pause" => "pause",
                    "stop" => "stop",
                    _ => "toggle",
                };
                let seq = self.queue_browser_command(browser, tab_id, action, 0.0);
                self.commands.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::info!(player = %id, action, seq, "queued a browser-tab command");
                Ok(id)
            }
            other => Err(format!(
                "unknown action '{other}' — use play, pause, toggle, next, previous or stop"
            )),
        }
    }

    /// What the extension is currently reporting, for `snapshot` and `/limitations`.
    pub fn browser_status(&self) -> serde_json::Value {
        let live = self.live_browser_sets();
        if live.is_empty() {
            return serde_json::json!({
                "connected": false,
                "note": "no browser extension is reporting. Media in a browser falls back to MPRIS, \
                         which on Firefox means no duration, no artwork and a playhead at zero — see \
                         browser/README.md",
            });
        }
        serde_json::json!({
            "connected": true,
            "browsers": live
                .iter()
                .map(|(k, (tabs, at))| {
                    serde_json::json!({"browser": k, "tabs": tabs.len(), "position_at": at})
                })
                .collect::<Vec<_>>(),
            "tabs": live.values().flat_map(|(t, _)| t.clone()).collect::<Vec<_>>(),
        })
    }

    pub fn players(&self) -> Vec<DeskPlayer> {
        self.players.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Resolve a player by full name, by a fragment, or "" for the most relevant one.
    fn resolve(&self, which: &str) -> Result<String, String> {
        let players = self.players();
        if players.is_empty() {
            return Err("no media players are running on the laptop".into());
        }
        if which.trim().is_empty() {
            // Already sorted playing-first, so the first entry is the one a bare command should hit.
            return Ok(players[0].id.clone());
        }
        if let Some(p) = players.iter().find(|p| p.id == which) {
            return Ok(p.id.clone());
        }
        let lower = which.to_lowercase();
        let hits: Vec<&DeskPlayer> = players
            .iter()
            .filter(|p| {
                p.id.to_lowercase().contains(&lower) || p.identity.to_lowercase().contains(&lower)
            })
            .collect();
        match hits.len() {
            0 => Err(format!("no player matching '{which}'")),
            1 => Ok(hits[0].id.clone()),
            _ => Err(format!(
                "'{which}' matches {}: {}",
                hits.len(),
                hits.iter().map(|p| p.identity.as_str()).collect::<Vec<_>>().join(", ")
            )),
        }
    }

    /// Resolve, refreshing first if nothing is cached yet.
    ///
    /// `players` is only written by `refresh`, which nothing calls before a command. So the first command
    /// after startup resolved against an empty list and answered "no media players are running" even with
    /// VLC playing — wrong, and unactionable.
    async fn resolve_fresh(&self, which: &str) -> Result<String, String> {
        if self.players().is_empty() {
            self.refresh().await;
        }
        self.resolve(which)
    }

    /// Run one transport action.
    pub async fn command(&self, which: &str, action: &str) -> Result<String, String> {
        let name = self.resolve_fresh(which).await?;
        if let Some((browser, tab_id)) = parse_tab_player_id(&name) {
            return self.browser_command(&browser, tab_id, action).await;
        }
        let player = zbus::Proxy::new(&self.conn, name.clone(), MPRIS_PATH, PLAYER_IFACE)
            .await
            .map_err(|e| format!("cannot reach {name}: {e}"))?;
        let method = match action {
            "play" => "Play",
            "pause" => "Pause",
            "toggle" | "playpause" => "PlayPause",
            "next" => "Next",
            "previous" | "prev" => "Previous",
            "stop" => "Stop",
            other => {
                return Err(format!(
                    "unknown action '{other}' — use play, pause, toggle, next, previous or stop"
                ))
            }
        };
        player
            .call_method(method, &())
            .await
            .map_err(|e| format!("{method} failed: {e}"))?;
        self.commands
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tracing::info!(player = %name, action, "laptop media command");
        Ok(name)
    }

    /// Jump to an absolute position, in milliseconds.
    pub async fn seek_to(&self, which: &str, position_ms: i64) -> Result<(), String> {
        // Range-checked before it is multiplied. `position_ms * 1000` with a peer-supplied i64 overflows —
        // panicking where overflow checks are on, and wrapping to a negative microsecond position where
        // they are not.
        if position_ms < 0 {
            return Err("a position cannot be negative".into());
        }
        if position_ms > 24 * 3600 * 1000 {
            return Err("that position is more than a day in; nothing plays for that long".into());
        }
        let name = self.resolve_fresh(which).await?;
        let current = self
            .players()
            .into_iter()
            .find(|p| p.id == name)
            .ok_or("that player disappeared")?;
        if !current.can_seek {
            return Err(format!("{} says it cannot seek", current.identity));
        }
        // A browser tab seeks by setting `video.currentTime`, which is the only way to seek *that* tab
        // and, unlike Firefox's MPRIS `SetPosition`, needs no track id.
        if let Some((browser, tab_id)) = parse_tab_player_id(&name) {
            let seq = self.queue_browser_command(&browser, tab_id, "seek", position_ms as f64);
            self.commands.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(player = %name, position_ms, seq, "queued a browser-tab seek");
            return Ok(());
        }
        let player = zbus::Proxy::new(&self.conn, name.clone(), MPRIS_PATH, PLAYER_IFACE)
            .await
            .map_err(|e| format!("cannot reach {name}: {e}"))?;
        // SetPosition needs the current track's id, because a position without one is ambiguous if the
        // track changed in between — which is exactly what MPRIS guards against by requiring it.
        let metadata: HashMap<String, zbus::zvariant::OwnedValue> =
            player.get_property("Metadata").await.unwrap_or_default();
        let track_id = metadata
            .get("mpris:trackid")
            .and_then(|v| zbus::zvariant::OwnedObjectPath::try_from(v.clone()).ok())
            .ok_or("that player does not expose a track id, so an absolute seek is not possible")?;
        player
            .call_method("SetPosition", &(track_id, position_ms * 1000))
            .await
            .map_err(|e| format!("SetPosition failed: {e}"))?;
        self.commands
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// Set a player's own volume, 0.0–1.0. Not the system volume.
    /// The laptop's master output volume, via WirePlumber.
    ///
    /// Separate from [`Self::set_volume`], which sets one player's own volume through MPRIS. Both are
    /// worth having: turning down a video is not the same as turning down the machine, and a remote that
    /// conflates them will always be wrong for one of the two.
    ///
    /// `wpctl` rather than the PipeWire API directly: this is one shell call on a user action, the tool
    /// ships with PipeWire, and reimplementing node lookup to save a process would be effort spent in the
    /// wrong place.
    /// Mute or unmute this laptop's own output, leaving the level alone.
    ///
    /// Separate from [`Self::set_master_volume`], which unmutes as a side effect because setting a
    /// level on a muted sink changes a number nobody can hear. This is the opposite intent: it exists
    /// so the laptop can go quiet *while still producing audio* for something else to play — sending
    /// this machine's sound to the phone captures the sink's monitor, which keeps working when the
    /// speakers are muted, because a monitor taps what is mixed rather than what is amplified.
    ///
    /// That is the whole reason "send sound to the phone" and "mute the laptop" are two switches and
    /// not one: muting is not part of routing, and someone may well want both ends audible.
    pub async fn set_master_mute(&self, muted: bool) -> Result<(), String> {
        let out = tokio::process::Command::new("wpctl")
            .args(["set-mute", "@DEFAULT_AUDIO_SINK@", if muted { "1" } else { "0" }])
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|e| format!("could not run wpctl: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "wpctl refused: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        tracing::info!(muted, "set the laptop's master mute");
        Ok(())
    }

    pub async fn set_master_volume(&self, level: f64) -> Result<(), String> {
        if !level.is_finite() {
            return Err("a volume has to be a real number".into());
        }
        let clamped = level.clamp(0.0, 1.0);
        let out = tokio::process::Command::new("wpctl")
            .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{clamped:.3}")])
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|e| format!("could not run wpctl: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "wpctl refused: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        // Unmuted explicitly. Setting a level on a muted sink changes a number nobody can hear, which
        // reads as the control being broken.
        //
        // **Except during stealth, where the silence is the feature.** Stealth mutes the speakers so a
        // laptop under a table stops filling the room; then one press of the phone's volume keys
        // arrived here, unmuted on the way past, and the room started playing again — silently, as far
        // as the phone was concerned, because it showed the level rising and nothing else. Reported as
        // *"if i press volume key on phone, it control laptop audio and it gets unmute."*
        //
        // Neither half was wrong on its own. Setting a level does imply you want to hear it — in every
        // context that existed before stealth did. The level still lands, so it is there when the room
        // is un-hidden; only the unmute is skipped.
        if clamped > 0.0 && crate::integration::stealth::hidden() {
            tracing::info!(
                "volume set while hidden: level applied, mute kept — stealth is the reason this sink \
                 is silent"
            );
        } else if clamped > 0.0 {
            let _ = tokio::process::Command::new("wpctl")
                .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "0"])
                .stdin(std::process::Stdio::null())
                .output()
                .await;
        }
        tracing::info!(level = clamped, "set the laptop's master volume");
        Ok(())
    }

    /// [`Self::set_master_volume`] without the log line, for the steps of a ramp.
    ///
    /// Split out rather than given a flag, because the log line is the record of a *user-visible*
    /// volume change and a ramp's twelve intermediate steps are not twelve of those — they would bury
    /// the volume-key path's one line per press, which is what the phone's slider is debugged from.
    async fn set_master_volume_silently(&self, level: f64) -> Result<(), String> {
        if !level.is_finite() {
            return Err("a volume has to be a real number".into());
        }
        let clamped = level.clamp(0.0, 1.0);
        let out = tokio::process::Command::new("wpctl")
            .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &format!("{clamped:.3}")])
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|e| format!("could not run wpctl: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "wpctl refused: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    }

    /// Move the master volume to `to` over a short ramp instead of in one jump.
    ///
    /// A call ducking the laptop mid-song used to be a step change, which is heard as a click or a
    /// lurch — the user asked for "a transient, not sudden". Ramping is also what makes the duck read
    /// as the laptop getting out of the way rather than as something breaking.
    ///
    /// The steps are equal in `wpctl`'s scale, which is cubed into amplitude on the way to the
    /// hardware (measured: 0.15 reports as -49 dB, 0.35 as -27 dB), so an even ramp here is already
    /// close to even in decibels — no curve of our own is needed on top.
    pub async fn ramp_master_volume(&self, to: f64, ms: u64) -> Result<(), String> {
        if !to.is_finite() {
            return Err("a volume has to be a real number".into());
        }
        let target = to.clamp(0.0, 1.0);
        let Some((from, _)) = self.master_volume().await else {
            // No reading to ramp *from*. Setting it outright is better than declining: the caller is
            // ducking for a call, and a call is not the moment to do nothing because of a lost read.
            return self.set_master_volume(target).await;
        };
        let points = ramp_points(from, target, RAMP_STEPS);
        let each = std::time::Duration::from_millis((ms / RAMP_STEPS.max(1) as u64).max(1));
        for level in &points {
            // Each step is one `wpctl` call at ~10 ms, so the sleep is what sets the pace. Errors end
            // the ramp rather than being retried per step: a failing `wpctl` will fail on all of them,
            // and a half-finished ramp still left the volume closer to where it was asked to go.
            if let Err(e) = self.set_master_volume_silently(*level).await {
                return Err(e);
            }
            tokio::time::sleep(each).await;
        }
        tracing::info!(from, to = target, over_ms = ms, "ramped the laptop's master volume");
        Ok(())
    }

    /// The laptop's master output volume and mute state, or `None` if it cannot be read.
    pub async fn master_volume(&self) -> Option<(f64, bool)> {
        let out = tokio::process::Command::new("wpctl")
            .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .ok()?;
        parse_master_volume(&String::from_utf8_lossy(&out.stdout))
    }

    pub async fn set_volume(&self, which: &str, level: f64) -> Result<f64, String> {
        // NaN survives `clamp` as NaN, and a NaN volume is undefined behaviour as far as the player is
        // concerned, so it is rejected rather than passed on.
        if !level.is_finite() {
            return Err("a volume has to be a real number".into());
        }
        let name = self.resolve_fresh(which).await?;
        let clamped = level.clamp(0.0, 1.0);
        // **The case MPRIS cannot express.** Its `Volume` is one property per browser *process*, so
        // turning one tab down turns every tab down. `video.volume` in the tab is per tab, which is why
        // this route exists at all.
        if let Some((browser, tab_id)) = parse_tab_player_id(&name) {
            let seq = self.queue_browser_command(&browser, tab_id, "volume", clamped);
            self.commands.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(player = %name, level = clamped, seq, "queued a browser-tab volume change");
            return Ok(clamped);
        }
        let player = zbus::Proxy::new(&self.conn, name.clone(), MPRIS_PATH, PLAYER_IFACE)
            .await
            .map_err(|e| format!("cannot reach {name}: {e}"))?;
        player
            .set_property("Volume", clamped)
            .await
            .map_err(|e| format!("cannot set the volume: {e}"))?;
        self.commands
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(clamped)
    }

    /// Watch MPRIS and push a fresh state whenever anything changes.
    ///
    /// Without this the plugin was inert in practice: `publish` only ran in answer to an inbound op, so the
    /// phone's remote showed whatever was true when it last asked and nothing ever corrected it. Pressing
    /// pause on the laptop left the phone offering a Pause button for a track that had already stopped.
    ///
    /// Signals rather than a poll. `PropertiesChanged` fires on exactly the transitions worth sending —
    /// play, pause, track change, seek, volume — so an idle laptop costs nothing, which matters because
    /// every one of these becomes a packet over the phone's link. A 1-second poll would have been ~86k
    /// wake-ups a day to catch a handful of real events.
    ///
    /// `NameOwnerChanged` is watched as well, because a player *appearing* or *quitting* changes the list
    /// without changing any property on it — Firefox closing a tab would otherwise leave a remote for a
    /// player that no longer exists.
    pub fn spawn_watcher(self: Arc<Self>) {
        // The browser sweeper is started from here rather than from `main.rs` so that the two things
        // which keep the player list honest — MPRIS signals, and browser-tab expiry — are started
        // together and cannot be wired up half way.
        self.clone().spawn_browser_sweeper();
        tokio::spawn(async move {
            if let Err(e) = self.watch().await {
                tracing::warn!("laptop-media watcher stopped: {e}");
            }
        });
    }

    async fn watch(&self) -> zbus::Result<()> {
        use futures_util::StreamExt as _;

        let dbus = zbus::fdo::DBusProxy::new(&self.conn).await?;
        // Two match rules on one connection. `PropertiesChanged` is filtered by interface here rather than
        // by sender, because MPRIS players come and go and a per-sender rule would need re-adding each time.
        let props = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.DBus.Properties")?
            .member("PropertiesChanged")?
            .build();
        let names = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.freedesktop.DBus")?
            .member("NameOwnerChanged")?
            .build();
        // `Seeked` is a separate signal and has to be watched separately, because the MPRIS spec
        // *excludes* `Position` from `PropertiesChanged` — a moving playhead would otherwise emit a
        // property change many times a second and flood the bus. The consequence of missing it is
        // specific and was reported from the phone: drag the seek bar, and no corrected position ever
        // arrives, so the slider is stranded wherever the UI left it until a play/pause happens to emit a
        // real property change and repair it.
        let seeked = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface("org.mpris.MediaPlayer2.Player")?
            .member("Seeked")?
            .build();
        dbus.add_match_rule(props).await?;
        dbus.add_match_rule(names).await?;
        dbus.add_match_rule(seeked).await?;

        let mut stream = zbus::MessageStream::from(&self.conn);
        tracing::info!("watching MPRIS for laptop playback changes");

        while let Some(Ok(msg)) = stream.next().await {
            let header = msg.header();
            let member = header.member().map(|m| m.as_str()).unwrap_or("");
            let relevant = match member {
                "PropertiesChanged" | "Seeked" => header
                    .path()
                    .is_some_and(|p| p.as_str() == "/org/mpris/MediaPlayer2"),
                // Only an MPRIS name coming or going; the session bus is busy with everything else.
                "NameOwnerChanged" => msg
                    .body()
                    .deserialize::<(String, String, String)>()
                    .map(|(name, _, _)| name.starts_with("org.mpris.MediaPlayer2."))
                    .unwrap_or(false),
                _ => false,
            };
            if !relevant {
                continue;
            }

            self.anchor_if_seeked(&msg).await;

            // Coalesced, except for a seek. A single play press emits PlaybackStatus, Metadata and
            // Position in quick succession, and a track change adds more — sending a packet for each
            // would triple the traffic for one user-visible event.
            //
            // A `Seeked` is different: its entire content is the new position, and the phone is sitting
            // there with a slider waiting to be told where it landed. Debouncing it adds the delay the
            // user feels as the bar hanging, and dragging the slider emits a burst of them, so the *last*
            // one is the one that matters — hence a short settle rather than none at all.
            let settle = if member == "Seeked" { SEEK_SETTLE } else { DEBOUNCE };
            tokio::time::sleep(settle).await;
            // The drained messages are still *inspected*, not merely thrown away. A seek emits a
            // `PropertiesChanged` and a `Seeked` together, so whichever arrived first put the other inside
            // this window — and blindly discarding it lost the only copy of the new playhead. That is why
            // the position stayed at zero after a seek even once `Seeked` was being watched.
            while let Ok(Some(Ok(drained))) = tokio::time::timeout(settle, stream.next()).await {
                self.anchor_if_seeked(&drained).await;
            }

            // Only when someone is listening. Refreshing calls out to every player over D-Bus, which is
            // wasted work with no phone connected.
            if self.peers.list().await.is_empty() {
                continue;
            }
            let sent = self.publish().await;
            tracing::debug!(sent, "pushed a laptop-media change");
        }
        Ok(())
    }

    /// Ask the phone to show (or stop showing) a laptop volume slider in its volume panel.
    ///
    /// Off by default on the phone. Android has a single declaration for "offer a slider in the volume
    /// panel" and "take the hardware volume keys", so enabling this necessarily does both — which is why
    /// it is a deliberate switch rather than a default, and why the CLI says so.
    ///
    /// The choice is remembered **here**, not only on the phone. Reported after a laptop reboot: "i
    /// don't see the volume bar of the laptop in phone". The phone does remember what it was last told,
    /// but nothing told it anything after a restart, and a switch that quietly goes away reads as the
    /// feature being broken. Recorded only once a phone has actually been told, so the file describes
    /// something that happened rather than something that was attempted.
    pub async fn set_volume_keys(&self, on: bool) -> usize {
        let sent = self
            .peers
            .broadcast(Packet::Plugin {
                plugin: "deskmedia".into(),
                body: serde_json::json!({"op": "volume_keys", "on": on}),
            })
            .await;
        if sent > 0 {
            remember_volume_keys(on);
        }
        sent
    }

    /// Tell a phone that has just connected what it was told last time.
    ///
    /// Called on every session open rather than at startup, because a broadcast at startup reaches
    /// nobody: the daemon is up long before any phone is. Silent when no choice was ever made — a
    /// laptop that has never asked for the slider must not start asking for it.
    pub async fn reassert_volume_keys(&self) {
        let Some(on) = recall_volume_keys() else { return };
        let sent = self
            .peers
            .broadcast(Packet::Plugin {
                plugin: "deskmedia".into(),
                body: serde_json::json!({"op": "volume_keys", "on": on}),
            })
            .await;
        tracing::info!(on, peers = sent, "re-asserted the laptop volume slider choice");
    }

    /// Watch the laptop's own volume and push it as it changes.
    ///
    /// Without this the slider on the phone only moved when the *phone* had asked for something: the plugin
    /// published state after an op and at no other time, so turning the laptop's volume up at the laptop
    /// left the phone showing a stale figure until the next command. The user's standing requirement is that
    /// everything syncs in real time, and a slider that silently disagrees with the machine is worse than no
    /// slider — you cannot tell a stale reading from a broken one.
    ///
    /// Event-driven rather than polled. `pactl subscribe` emits a line per change — measured here as
    /// `Event 'change' on sink #50` when the volume moved — so there is no interval to choose and no cost
    /// while nothing is happening. Polling would have to run several times a second to feel immediate, which
    /// is a shell process several times a second for a value that changes a few times an hour.
    ///
    /// Three details that are not obvious:
    ///
    /// * **Coalesced.** Dragging a slider on the laptop emits a burst of change events. A short settle
    ///   window turns a drag into one push rather than thirty, which matters because each push carries the
    ///   whole player list.
    /// * **Deduplicated.** Our own `set_master_volume` already publishes, and it also causes an event, so
    ///   without comparing against the last sent value every phone-initiated change would be published
    ///   twice. Comparing also means a `change` event about something else on the sink — a route change, a
    ///   port switch — costs nothing.
    /// * **Restarted.** If `pactl` dies the watch is silently over, which is the failure that would look
    ///   exactly like the bug this fixes. It is respawned after a pause rather than left dead.
    pub async fn watch_master_volume(self: std::sync::Arc<Self>) {
        use tokio::io::AsyncBufReadExt;

        // Volume is a float; compare with a tolerance rather than for equality. `wpctl` reports two
        // decimals, so anything finer than this is noise from the read rather than a real change.
        const EPSILON: f64 = 0.005;
        const SETTLE: std::time::Duration = std::time::Duration::from_millis(120);
        const RESPAWN: std::time::Duration = std::time::Duration::from_secs(10);

        let mut last: Option<(f64, bool)> = self.master_volume().await;
        loop {
            let child = tokio::process::Command::new("pactl")
                .arg("subscribe")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            let mut child = match child {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("cannot watch the laptop's volume: {e}");
                    tokio::time::sleep(RESPAWN).await;
                    continue;
                }
            };
            let Some(stdout) = child.stdout.take() else {
                tokio::time::sleep(RESPAWN).await;
                continue;
            };
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            tracing::debug!("watching the laptop's volume for outside changes");

            while let Ok(Some(line)) = lines.next_line().await {
                // Sinks only. Client and source events fire constantly — every `wpctl` invocation is
                // itself a client appearing and disappearing — and none of them can change the level.
                if !line.contains("on sink") {
                    continue;
                }
                // Let the burst finish before reading, so a drag is one push.
                tokio::time::sleep(SETTLE).await;
                // Drain whatever else arrived while settling. The lines are discarded on purpose — the
                // read below is the authority on the value, and these only say that *something* changed.
                // The timeout is the loop's exit: no further line within 20ms means the burst is over.
                while let Ok(Ok(Some(_))) = tokio::time::timeout(
                    std::time::Duration::from_millis(20),
                    lines.next_line(),
                )
                .await
                {}

                let now = self.master_volume().await;
                let changed = match (last, now) {
                    (Some((a, am)), Some((b, bm))) => (a - b).abs() > EPSILON || am != bm,
                    (None, Some(_)) | (Some(_), None) => true,
                    (None, None) => false,
                };
                if changed {
                    last = now;
                    let sent = self.publish().await;
                    // Info, not debug, and deliberately so: this is a user-visible sync and a silent one
                    // cannot be told from a broken one. The default filter drops debug entirely — which is
                    // how the first version of this looked like it was doing nothing when it was working.
                    // It is quiet in practice: the level changes a few times an hour, and the 120ms settle
                    // window turns a drag or a duck ramp into two or three lines rather than thirty.
                    tracing::info!(
                        level = now.map(|(v, _)| v),
                        peers = sent,
                        "the laptop's volume changed outside Orbit; pushed it to the phone"
                    );
                }
            }

            // `pactl` ended. Nothing above returns, so reaching here means the pipe closed.
            tracing::debug!("the volume watch ended; restarting it");
            let _ = child.kill().await;
            tokio::time::sleep(RESPAWN).await;
        }
    }

    /// Push the current state to the phone.
    pub async fn publish(&self) -> usize {
        let players = self.refresh().await;
        let master = self.master_volume().await;
        self.peers
            .broadcast(Packet::Plugin {
                plugin: "deskmedia".into(),
                body: serde_json::json!({
                    "op": "state",
                    "players": players,
                    // Sent so the phone can offer a master slider without having to ask separately.
                    // `null` when it cannot be read, rather than a confident zero.
                    "master_volume": master.map(|(v, _)| v),
                    "master_muted": master.map(|(_, m)| m),
                }),
            })
            .await
    }
}

#[async_trait::async_trait]
impl Plugin for DeskMediaPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "deskmedia",
            display_name: "Laptop media",
            description: "Control the laptop's own players from the phone — Firefox, VLC, anything \
                          that speaks MPRIS. Play, pause, skip, seek and per-player volume. With the \
                          browser extension installed, one player per browser tab, with a real \
                          playhead, duration, artwork and per-tab volume.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        PluginCost {
            // Nothing is polled: state goes out when the phone asks or when something is commanded, and
            // the playhead is extrapolated from a timestamp rather than refreshed.
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 12_000,
            laptop_rss_bytes: 64 * 1024,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // The browser extension counts as a source, so a laptop whose only player is a tab the
        // extension is reporting is Ready rather than "no players are running".
        let tabs: usize = self.live_browser_sets().values().map(|(t, _)| t.len()).sum();
        if self.discover().await.is_empty() && tabs == 0 {
            return PluginState::Degraded {
                reason: "no MPRIS players are running. Start something that plays audio or video — \
                         Firefox, VLC — and it appears here with no configuration."
                    .into(),
            };
        }
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "players": self.players(),
            "commands_run": self.commands.load(std::sync::atomic::Ordering::Relaxed),
            "browser_extension": self.browser_status(),
            "note": "position is a (position_us, position_at) pair so a progress bar can be \
                     extrapolated instead of polled",
        })
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        let which = body.get("player").and_then(|v| v.as_str()).unwrap_or("");
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            "get" => {
                self.publish().await;
            }
            "command" => {
                let action = body.get("action").and_then(|v| v.as_str()).unwrap_or("");
                match self.command(which, action).await {
                    // The state is republished after every command so the phone's buttons reflect what
                    // actually happened, rather than what it assumed would happen.
                    Ok(_) => {
                        self.publish().await;
                    }
                    Err(e) => tracing::warn!("laptop media command failed: {e}"),
                }
            }
            "seek" => {
                let pos = body.get("position_ms").and_then(|v| v.as_i64()).unwrap_or(0);
                if let Err(e) = self.seek_to(which, pos).await {
                    tracing::warn!("seek failed: {e}");
                }
                self.publish().await;
            }
            "volume" => {
                let level = body.get("level").and_then(|v| v.as_f64()).unwrap_or(-1.0);
                if level < 0.0 {
                    return;
                }
                // Two different things a person can mean by "the laptop's volume", and they are not
                // interchangeable: the *player's* volume (this track, this app) and the *master* output
                // (everything). Defaults to the player, because that is what the media card is about and
                // what every previous version of this op did.
                let scope = body.get("scope").and_then(|v| v.as_str()).unwrap_or("player");
                let result = match scope {
                    "master" | "system" | "output" => self.set_master_volume(level).await,
                    _ => self.set_volume(which, level).await.map(|_| ()),
                };
                if let Err(e) = result {
                    tracing::warn!(scope, "volume failed: {e}");
                }
                self.publish().await;
            }
            // BACKLOG #62's phone half. The phone's speaker glyph used to drop the level to zero and
            // remember where it had been, because a remote-playback `VolumeProvider` carries a level
            // and no mute bit. This is the real thing, so the level survives the mute.
            crate::protocol::mute::OP => {
                match crate::protocol::mute::parse(&body) {
                    Ok(want) => {
                        if let Err(e) = self.set_master_mute(want).await {
                            tracing::warn!("the phone asked to mute this laptop and it failed: {e}");
                        }
                        // Republished either way, exactly as the commands above are: the phone draws
                        // the glyph from `master_muted`, so it has to hear what actually happened
                        // rather than what it assumed.
                        self.publish().await;
                    }
                    // Logged with the reason, not dropped. A packet ignored in silence is how the
                    // scope rule would otherwise be discovered by guesswork.
                    Err(e) => tracing::warn!("deskmedia mute refused: {e}"),
                }
            }
            other => tracing::debug!("deskmedia: ignoring op '{other}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn plugin() -> DeskMediaPlugin {
        let conn = zbus::Connection::session().await.expect("session bus");
        DeskMediaPlugin::new(Arc::new(Sessions::default()), conn)
    }

    fn player(id: &str, identity: &str, status: &str) -> DeskPlayer {
        DeskPlayer {
            id: id.into(),
            identity: identity.into(),
            status: status.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_volume_line_parses_into_a_level_and_a_mute_flag() {
        assert_eq!(parse_master_volume("Volume: 0.42\n"), Some((0.42, false)));
        assert_eq!(parse_master_volume("Volume: 0.00 [MUTED]\n"), Some((0.00, true)));
        assert_eq!(parse_master_volume("Volume: 1.00\n"), Some((1.00, false)));
    }

    #[test]
    fn a_volume_above_one_hundred_percent_is_clamped_rather_than_passed_on() {
        // GNOME's `allow-volume-above-100-percent` lets the sink go to 150%, and `wpctl` reports it as
        // 1.50. The wire's `master_volume` is a 0.0-1.0 fraction, so it is clamped here once instead of
        // being clamped (or not) by every consumer. See `parse_master_volume`.
        assert_eq!(parse_master_volume("Volume: 1.50\n"), Some((1.0, false)));
        assert_eq!(parse_master_volume("Volume: 1.50 [MUTED]\n"), Some((1.0, true)));
        // The mute flag still survives the clamp, and a negative reading cannot become a negative level.
        assert_eq!(parse_master_volume("Volume: -0.20\n"), Some((0.0, false)));
    }

    #[test]
    fn an_unparseable_volume_line_is_none_rather_than_a_made_up_level() {
        assert_eq!(parse_master_volume(""), None);
        assert_eq!(parse_master_volume("Volume:\n"), None);
        // `wpctl`'s own failure output. It has a number in it, which is exactly why the parser insists
        // on the `Volume:` prefix instead of trusting the second token.
        assert_eq!(parse_master_volume("Node 50 not found\n"), None);
        assert_eq!(parse_master_volume("Object '@DEFAULT_AUDIO_SINK@' not found\n"), None);
        // NaN parses as an f64 but is not a level; it would poison every comparison downstream.
        assert_eq!(parse_master_volume("Volume: NaN\n"), None);
    }

    #[tokio::test]
    async fn a_bare_command_targets_the_playing_player_not_a_paused_one() {
        // Sorted playing-first by `refresh`, so the first entry is what an unqualified command hits. A
        // paused Spotify must not steal a command meant for the video that is actually running.
        let p = plugin().await;
        *p.players.write().unwrap() = vec![
            player("org.mpris.MediaPlayer2.vlc", "VLC", "Playing"),
            player("org.mpris.MediaPlayer2.spotify", "Spotify", "Paused"),
        ];
        assert_eq!(p.resolve("").unwrap(), "org.mpris.MediaPlayer2.vlc");
    }

    #[tokio::test]
    async fn a_fragment_resolves_and_an_ambiguous_one_is_refused() {
        let p = plugin().await;
        *p.players.write().unwrap() = vec![
            player("org.mpris.MediaPlayer2.firefox.instance_1", "Mozilla Firefox", "Playing"),
            player("org.mpris.MediaPlayer2.firefox.instance_2", "Mozilla Firefox", "Paused"),
            player("org.mpris.MediaPlayer2.vlc", "VLC", "Stopped"),
        ];
        assert_eq!(p.resolve("vlc").unwrap(), "org.mpris.MediaPlayer2.vlc");
        let err = p.resolve("firefox").unwrap_err();
        assert!(err.contains("matches 2"), "{err}");
    }

    #[tokio::test]
    async fn with_no_players_the_error_says_so_rather_than_naming_a_missing_one() {
        let p = plugin().await;
        let err = p.resolve("").unwrap_err();
        assert!(err.contains("no media players"), "{err}");
    }

    #[tokio::test]
    async fn an_unknown_action_is_refused_with_the_alternatives() {
        let p = plugin().await;
        *p.players.write().unwrap() = vec![player("org.mpris.MediaPlayer2.vlc", "VLC", "Playing")];
        let err = p.command("", "explode").await.unwrap_err();
        assert!(err.contains("play, pause, toggle"), "{err}");
    }

    #[tokio::test]
    async fn an_absurd_seek_position_is_refused_rather_than_overflowing() {
        let p = plugin().await;
        let mut vlc = player("org.mpris.MediaPlayer2.vlc", "VLC", "Playing");
        vlc.can_seek = true;
        *p.players.write().unwrap() = vec![vlc];
        // i64::MAX * 1000 overflows; this must be refused before the multiply.
        assert!(p.seek_to("", i64::MAX).await.is_err());
        assert!(p.seek_to("", -1).await.is_err());
    }

    #[test]
    fn a_ramp_ends_exactly_on_the_target_and_never_overshoots() {
        // The last point being exact is what makes a duck's restore return to the real previous
        // level; an accumulated step size leaves it a rounding error low, for ever.
        let up = ramp_points(0.2, 0.5, 12);
        assert_eq!(up.len(), 12);
        assert_eq!(*up.last().unwrap(), 0.5);
        assert!(up.windows(2).all(|w| w[0] <= w[1]), "{up:?}");
        assert!(up.iter().all(|v| (0.2..=0.5).contains(v)), "{up:?}");

        let down = ramp_points(0.5, 0.25, 12);
        assert_eq!(*down.last().unwrap(), 0.25);
        assert!(down.windows(2).all(|w| w[0] >= w[1]), "{down:?}");

        // A ramp to where it already is is a no-op, not a divide by zero.
        assert!(ramp_points(0.3, 0.3, 12).iter().all(|v| *v == 0.3));
    }

    #[tokio::test]
    async fn a_nonsense_volume_is_refused() {
        let p = plugin().await;
        *p.players.write().unwrap() = vec![player("org.mpris.MediaPlayer2.vlc", "VLC", "Playing")];
        assert!(p.set_volume("", f64::NAN).await.is_err());
        assert!(p.set_volume("", f64::INFINITY).await.is_err());
    }

    #[tokio::test]
    async fn seeking_a_player_that_cannot_seek_is_refused_before_anything_is_sent() {
        // A live stream reports CanSeek false. Trying anyway produces a confusing D-Bus error rather than
        // an answer the user can act on.
        let p = plugin().await;
        let mut vlc = player("org.mpris.MediaPlayer2.vlc", "VLC", "Playing");
        vlc.can_seek = false;
        *p.players.write().unwrap() = vec![vlc];
        let err = p.seek_to("", 5000).await.unwrap_err();
        assert!(err.contains("cannot seek"), "{err}");
    }
}

#[cfg(test)]
mod browser_tests {
    use super::*;

    async fn plugin() -> DeskMediaPlugin {
        let conn = zbus::Connection::session().await.expect("session bus");
        DeskMediaPlugin::new(Arc::new(Sessions::default()), conn)
    }

    fn mpris(id: &str, status: &str) -> DeskPlayer {
        DeskPlayer { id: id.into(), identity: id.into(), status: status.into(), ..Default::default() }
    }

    fn report(tabs: &str) -> String {
        format!("{{\"browser\":\"firefox\",\"tabs\":[{tabs}]}}")
    }

    // ── parsing ──────────────────────────────────────────────────────────────────────────────

    #[test]
    fn a_full_report_parses_into_the_real_numbers_the_page_gave() {
        // The whole point of the extension, as one assertion: a duration and a playhead that MPRIS
        // either withheld or reported as zero.
        let (browser, tabs) = parse_browser_report(&report(
            r#"{"tab_id":3,"status":"Playing","title":"A clip","artist":"Someone",
                "album":"An album","site":"example.com","url":"https://example.com/watch",
                "position_us":9591904,"length_us":95000000,"volume":0.8,"can_seek":true}"#,
        ))
        .expect("a well-formed report");
        assert_eq!(browser, "firefox");
        assert_eq!(tabs.len(), 1);
        let t = &tabs[0];
        assert_eq!(t.tab_id, 3);
        assert_eq!(t.position_us, 9_591_904);
        assert_eq!(t.length_us, 95_000_000);
        assert_eq!(t.volume, Some(0.8));
        assert!(t.can_seek);
        assert_eq!(t.title.as_deref(), Some("A clip"));
    }

    #[test]
    fn an_unknown_browser_is_refused_rather_than_accepted_as_a_new_kind() {
        // This field decides which MPRIS entry gets superseded. Accepting a typo would leave the tab
        // players sitting *alongside* the browser's MPRIS player — two remotes for one video.
        let err = parse_browser_report(r#"{"browser":"safari","tabs":[]}"#).unwrap_err();
        assert!(err.contains("unknown browser"), "{err}");
        assert!(err.contains("firefox"), "the error must name what is accepted: {err}");
    }

    #[test]
    fn an_empty_tab_list_is_valid_and_means_nothing_is_playing() {
        // It is how a browser says "the last video stopped". Refusing it would leave a phantom player
        // until the TTL expired.
        let (_, tabs) = parse_browser_report(r#"{"browser":"firefox","tabs":[]}"#).unwrap();
        assert!(tabs.is_empty());
    }

    #[test]
    fn a_duplicate_tab_id_is_refused() {
        // Two players with one id makes `resolve` permanently ambiguous for that player.
        let err = parse_browser_report(&report(
            r#"{"tab_id":1,"status":"Playing"},{"tab_id":1,"status":"Paused"}"#,
        ))
        .unwrap_err();
        assert!(err.contains("twice"), "{err}");
    }

    #[test]
    fn an_unknown_status_is_refused_rather_than_defaulted() {
        let err = parse_browser_report(&report(r#"{"tab_id":1,"status":"Buffering"}"#)).unwrap_err();
        assert!(err.contains("Playing, Paused or Stopped"), "{err}");
        // And a missing one, which would otherwise silently become "not playing".
        assert!(parse_browser_report(&report(r#"{"tab_id":1}"#)).is_err());
    }

    #[test]
    fn absurd_and_nonsense_positions_are_clamped_not_believed() {
        // `video.currentTime` is legitimately NaN before metadata loads, and `duration` is Infinity for
        // a live stream. Both have to arrive as 0 — "unknown" — and never as a negative or overflowing
        // microsecond count that something downstream multiplies.
        let (_, tabs) = parse_browser_report(&report(
            r#"{"tab_id":1,"status":"Playing","position_us":-500,"length_us":9e30}"#,
        ))
        .unwrap();
        assert_eq!(tabs[0].position_us, 0);
        assert_eq!(tabs[0].length_us, MAX_MEDIA_US);
        let (_, tabs) = parse_browser_report(&report(
            r#"{"tab_id":1,"status":"Playing","position_us":null,"length_us":null}"#,
        ))
        .unwrap();
        assert_eq!((tabs[0].position_us, tabs[0].length_us), (0, 0));
    }

    #[test]
    fn a_volume_outside_the_range_is_clamped_and_a_missing_one_stays_absent() {
        let (_, tabs) = parse_browser_report(&report(
            r#"{"tab_id":1,"status":"Playing","volume":1.9},
               {"tab_id":2,"status":"Playing","volume":-1},
               {"tab_id":3,"status":"Playing"}"#,
        ))
        .unwrap();
        assert_eq!(tabs[0].volume, Some(1.0));
        assert_eq!(tabs[1].volume, Some(0.0));
        // Absent, not a confident zero: a player with no volume control must not get a slider at 0%.
        assert_eq!(tabs[2].volume, None);
    }

    #[test]
    fn only_http_urls_survive_the_parse() {
        // These strings are handed to the phone and fed to `artwork`. A `javascript:` or `data:` URL has
        // no business in either, and the check lives in the parser so no later consumer can forget it.
        let (_, tabs) = parse_browser_report(&report(
            r#"{"tab_id":1,"status":"Playing","url":"javascript:alert(1)",
                "art":"data:image/png;base64,AAAA"}"#,
        ))
        .unwrap();
        assert_eq!(tabs[0].url, None);
        assert_eq!(tabs[0].art, None);
    }

    #[test]
    fn a_tab_with_no_artwork_still_gets_it_from_a_youtube_url() {
        // The same derivation MPRIS already relies on, reused rather than reimplemented in JavaScript.
        let (_, tabs) = parse_browser_report(&report(
            r#"{"tab_id":1,"status":"Playing","url":"https://www.youtube.com/watch?v=awciNTUNY3w"}"#,
        ))
        .unwrap();
        assert_eq!(
            tabs[0].art.as_deref(),
            Some("https://i.ytimg.com/vi/awciNTUNY3w/hqdefault.jpg")
        );
    }

    #[test]
    fn an_enormous_title_is_clipped_on_a_character_boundary() {
        // A page controls its own <title> and this string reaches a phone's lock screen. Clipped rather
        // than refused: a very long title is ordinary web content.
        let long = "é".repeat(600); // 1200 bytes, so the cut lands mid-character if done by bytes
        let body = serde_json::json!({
            "browser": "firefox",
            "tabs": [{"tab_id": 1, "status": "Playing", "title": long}],
        })
        .to_string();
        let (_, tabs) = parse_browser_report(&body).unwrap();
        let title = tabs[0].title.as_deref().unwrap();
        assert!(title.len() <= MAX_TEXT_BYTES, "{} bytes", title.len());
        assert!(title.chars().all(|c| c == 'é'), "clipped mid-character");
    }

    #[test]
    fn more_tabs_than_the_cap_are_refused_with_the_count() {
        let tabs: Vec<String> = (0..MAX_BROWSER_TABS + 1)
            .map(|i| format!(r#"{{"tab_id":{i},"status":"Paused"}}"#))
            .collect();
        let err = parse_browser_report(&report(&tabs.join(","))).unwrap_err();
        assert!(err.contains(&format!("{}", MAX_BROWSER_TABS + 1)), "{err}");
    }

    // ── player ids ───────────────────────────────────────────────────────────────────────────

    #[test]
    fn a_tab_player_id_round_trips_and_never_looks_like_a_dbus_name() {
        let id = tab_player_id("firefox", 42);
        assert_eq!(parse_tab_player_id(&id), Some(("firefox".into(), 42)));
        // Every command path builds a zbus proxy from a player id, so an id shaped like an MPRIS bus
        // name would be dialled on D-Bus instead of routed to the extension.
        assert!(!id.starts_with(MPRIS_PREFIX));
    }

    #[test]
    fn an_mpris_name_is_never_mistaken_for_a_tab() {
        for name in [
            "org.mpris.MediaPlayer2.firefox.instance_1_122",
            "org.mpris.MediaPlayer2.vlc",
            "browser:safari:1",  // not a browser kind we accept
            "browser:firefox",   // no tab id
            "browser:firefox:x", // not a number
            "",
        ] {
            assert_eq!(parse_tab_player_id(name), None, "{name}");
        }
    }

    #[test]
    fn an_mpris_bus_name_maps_to_the_browser_it_belongs_to() {
        assert_eq!(
            mpris_browser_kind("org.mpris.MediaPlayer2.firefox.instance_1_122"),
            Some("firefox")
        );
        for name in ["chromium.instance1", "google-chrome", "brave", "msedge", "vivaldi"] {
            assert_eq!(
                mpris_browser_kind(&format!("{MPRIS_PREFIX}{name}")),
                Some("chromium"),
                "{name}"
            );
        }
        // Everything else must be left alone by the merge — this is what keeps VLC working.
        assert_eq!(mpris_browser_kind("org.mpris.MediaPlayer2.vlc"), None);
        assert_eq!(mpris_browser_kind("org.mpris.MediaPlayer2.spotify"), None);
    }

    // ── the merge ────────────────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn with_no_extension_reporting_the_mpris_list_is_returned_untouched() {
        // The no-extension case, which is every laptop without it installed and must not change.
        let p = plugin().await;
        let before = vec![
            mpris("org.mpris.MediaPlayer2.firefox.instance_1", "Playing"),
            mpris("org.mpris.MediaPlayer2.vlc", "Paused"),
        ];
        assert_eq!(p.merge_browser_tabs(before.clone()).len(), 2);
        assert_eq!(
            p.merge_browser_tabs(before)
                .into_iter()
                .map(|x| x.id)
                .collect::<Vec<_>>(),
            vec!["org.mpris.MediaPlayer2.firefox.instance_1", "org.mpris.MediaPlayer2.vlc"]
        );
    }

    #[tokio::test]
    async fn tabs_supersede_their_own_browser_and_leave_every_other_player_alone() {
        let p = plugin().await;
        let (browser, tabs) = parse_browser_report(&report(
            r#"{"tab_id":1,"status":"Playing","site":"youtube.com","length_us":95000000},
               {"tab_id":2,"status":"Paused","site":"vimeo.com","length_us":60000000}"#,
        ))
        .unwrap();
        p.ingest_browser(browser, tabs).await;

        let merged = p.merge_browser_tabs(vec![
            mpris("org.mpris.MediaPlayer2.firefox.instance_1", "Playing"),
            mpris("org.mpris.MediaPlayer2.vlc", "Paused"),
            mpris("org.mpris.MediaPlayer2.spotify", "Playing"),
        ]);
        let ids: Vec<&str> = merged.iter().map(|p| p.id.as_str()).collect();
        // Firefox's single entry is gone, replaced by one per tab.
        assert!(!ids.iter().any(|i| i.contains("firefox.instance")), "{ids:?}");
        assert!(ids.contains(&"browser:firefox:1"), "{ids:?}");
        assert!(ids.contains(&"browser:firefox:2"), "{ids:?}");
        // VLC and Spotify are why MPRIS is not being replaced. They must survive untouched.
        assert!(ids.contains(&"org.mpris.MediaPlayer2.vlc"), "{ids:?}");
        assert!(ids.contains(&"org.mpris.MediaPlayer2.spotify"), "{ids:?}");
        assert_eq!(merged.len(), 4);
    }

    #[tokio::test]
    async fn a_stale_report_expires_and_the_browsers_own_mpris_player_comes_back() {
        // The failure mode has to be the old, narrower media card — never a missing player.
        let p = plugin().await;
        let (browser, tabs) =
            parse_browser_report(&report(r#"{"tab_id":1,"status":"Playing"}"#)).unwrap();
        p.ingest_browser(browser.clone(), tabs.clone()).await;
        assert_eq!(
            p.merge_browser_tabs(vec![mpris("org.mpris.MediaPlayer2.firefox.i1", "Playing")])[0].id,
            "browser:firefox:1"
        );

        // Age the stored set past the TTL by hand, rather than sleeping 90 seconds in a unit test.
        {
            let mut sets = p.browser.write().unwrap();
            let set = sets.get_mut("firefox").unwrap();
            set.seen = std::time::Instant::now() - BROWSER_TTL - std::time::Duration::from_secs(1);
        }
        let merged = p.merge_browser_tabs(vec![mpris("org.mpris.MediaPlayer2.firefox.i1", "Playing")]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, "org.mpris.MediaPlayer2.firefox.i1");
    }

    #[tokio::test]
    async fn expiry_is_reported_so_it_can_be_pushed_rather_than_only_noticed_on_read() {
        // The sweeper's whole job. Pruning on read alone left `players` — and therefore the phone —
        // showing a remote for a video that had stopped, while the snapshot's `connected` said false.
        let p = plugin().await;
        let (browser, tabs) =
            parse_browser_report(&report(r#"{"tab_id":1,"status":"Playing"}"#)).unwrap();
        p.ingest_browser(browser, tabs).await;
        assert_eq!(p.expire_stale_browsers(), 0, "a fresh set must not expire");
        {
            let mut sets = p.browser.write().unwrap();
            sets.get_mut("firefox").unwrap().seen =
                std::time::Instant::now() - BROWSER_TTL - std::time::Duration::from_secs(1);
        }
        // A read must not consume the expiry, or the sweeper never gets to push it — which is the bug
        // that left `connected: false` sitting next to a stale tab player.
        assert!(p.live_browser_sets().is_empty(), "a reader must already disbelieve a stale set");
        assert_eq!(p.expire_stale_browsers(), 1, "a stale set must be reported as expired");
        assert_eq!(p.expire_stale_browsers(), 0, "and only once");
    }

    #[tokio::test]
    async fn skip_capabilities_are_copied_from_the_browsers_mpris_entry_not_invented() {
        // next/previous are routed to MPRIS, so claiming them when there is no MPRIS player to route to
        // would put a dead button on the phone.
        let p = plugin().await;
        let (browser, tabs) =
            parse_browser_report(&report(r#"{"tab_id":1,"status":"Playing"}"#)).unwrap();
        p.ingest_browser(browser, tabs).await;

        let mut ff = mpris("org.mpris.MediaPlayer2.firefox.i1", "Playing");
        ff.can_next = true;
        ff.can_previous = true;
        let with = p.merge_browser_tabs(vec![ff]);
        assert!(with[0].can_next && with[0].can_previous);

        // No MPRIS entry at all — the browser published none, which was observed live. No buttons.
        let without = p.merge_browser_tabs(vec![]);
        assert!(!without[0].can_next && !without[0].can_previous);
    }

    #[tokio::test]
    async fn two_tabs_on_one_site_are_given_names_that_tell_them_apart() {
        // Two YouTube tabs is the ordinary case, not an exotic one, and two identical entries in a
        // player picker is not a picker.
        let p = plugin().await;
        let (browser, tabs) = parse_browser_report(&report(
            r#"{"tab_id":1,"status":"Playing","site":"youtube.com"},
               {"tab_id":2,"status":"Playing","site":"youtube.com"},
               {"tab_id":3,"status":"Playing","site":"vimeo.com"}"#,
        ))
        .unwrap();
        p.ingest_browser(browser, tabs).await;
        let names: HashMap<String, String> = p
            .merge_browser_tabs(vec![])
            .into_iter()
            .map(|x| (x.id, x.identity))
            .collect();
        assert_eq!(names["browser:firefox:1"], "Firefox · youtube.com #1");
        assert_eq!(names["browser:firefox:2"], "Firefox · youtube.com #2");
        // The unambiguous one keeps the clean name.
        assert_eq!(names["browser:firefox:3"], "Firefox · vimeo.com");
    }

    #[tokio::test]
    async fn a_muted_tab_reports_silence_rather_than_a_level_nobody_can_hear() {
        let p = plugin().await;
        let (browser, tabs) = parse_browser_report(&report(
            r#"{"tab_id":1,"status":"Playing","volume":0.8,"muted":true}"#,
        ))
        .unwrap();
        p.ingest_browser(browser, tabs).await;
        assert_eq!(p.merge_browser_tabs(vec![])[0].volume, Some(0.0));
    }

    // ── the command queue ────────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn a_fresh_client_is_told_the_sequence_number_and_given_no_backlog() {
        // Replaying whatever queued while the browser was closed would pause a video the instant it
        // was opened.
        let p = plugin().await;
        p.queue_browser_command("firefox", 1, "pause", 0.0);
        let (seq, commands) = p
            .take_browser_commands(None, std::time::Duration::from_secs(5))
            .await;
        assert_eq!(seq, 1);
        assert!(commands.is_empty(), "a new client must not be handed a backlog: {commands:?}");
    }

    #[tokio::test]
    async fn a_queued_command_is_delivered_once_and_not_again() {
        let p = plugin().await;
        let seq = p.queue_browser_command("firefox", 7, "seek", 70_000.0);
        let (high, commands) = p
            .take_browser_commands(Some(0), std::time::Duration::from_millis(50))
            .await;
        assert_eq!(high, seq);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0]["action"], "seek");
        assert_eq!(commands[0]["tab_id"], 7);
        assert_eq!(commands[0]["value"], 70_000.0);
        // Acknowledged by passing the sequence back, so the same command is not applied twice.
        let (_, again) = p
            .take_browser_commands(Some(high), std::time::Duration::from_millis(50))
            .await;
        assert!(again.is_empty(), "{again:?}");
    }

    #[tokio::test]
    async fn an_empty_long_poll_waits_and_then_returns_empty_rather_than_erroring() {
        let p = plugin().await;
        let started = std::time::Instant::now();
        let (_, commands) = p
            .take_browser_commands(Some(0), std::time::Duration::from_millis(120))
            .await;
        assert!(commands.is_empty());
        // It really waited rather than spinning, which is what keeps an idle laptop at one request per
        // window instead of a stream of them.
        assert!(started.elapsed() >= std::time::Duration::from_millis(100), "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn a_command_queued_during_a_poll_wakes_it_immediately() {
        // The whole reason for the long poll: a pause pressed on the phone must not wait out a poll
        // interval.
        let p = Arc::new(plugin().await);
        let waiter = {
            let p = p.clone();
            tokio::spawn(async move {
                p.take_browser_commands(Some(0), std::time::Duration::from_secs(10)).await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let started = std::time::Instant::now();
        p.queue_browser_command("firefox", 3, "pause", 0.0);
        let (_, commands) = waiter.await.unwrap();
        assert_eq!(commands.len(), 1);
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn the_queue_is_bounded_and_drops_history_rather_than_the_newest_command() {
        let p = plugin().await;
        for i in 0..(BROWSER_QUEUE_CAP + 10) {
            p.queue_browser_command("firefox", i as i64, "pause", 0.0);
        }
        let (_, commands) = p
            .take_browser_commands(Some(0), std::time::Duration::from_millis(20))
            .await;
        assert_eq!(commands.len(), BROWSER_QUEUE_CAP);
        // The last one queued survived; the first ones did not.
        let last = commands.last().unwrap()["tab_id"].as_i64().unwrap();
        assert_eq!(last, (BROWSER_QUEUE_CAP + 9) as i64);
    }

    #[tokio::test]
    async fn a_command_older_than_its_ttl_is_dropped_rather_than_delivered_late() {
        // A pause that arrives forty seconds late is not a pause, it is a surprise.
        let p = plugin().await;
        p.queue_browser_command("firefox", 1, "pause", 0.0);
        {
            let mut q = p.queue.lock().unwrap();
            q[0].at = std::time::Instant::now() - BROWSER_COMMAND_TTL - std::time::Duration::from_secs(1);
        }
        let (_, commands) = p
            .take_browser_commands(Some(0), std::time::Duration::from_millis(20))
            .await;
        assert!(commands.is_empty(), "{commands:?}");
    }

    // ── command routing ──────────────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn a_tab_command_is_queued_for_the_extension_instead_of_dialled_on_dbus() {
        let p = plugin().await;
        let (browser, tabs) = parse_browser_report(&report(
            r#"{"tab_id":5,"status":"Playing","site":"example.com","length_us":95000000,"can_seek":true}"#,
        ))
        .unwrap();
        p.ingest_browser(browser, tabs).await;

        assert_eq!(p.command("browser:firefox:5", "pause").await.unwrap(), "browser:firefox:5");
        p.seek_to("browser:firefox:5", 70_000).await.unwrap();
        assert_eq!(p.set_volume("browser:firefox:5", 0.3).await.unwrap(), 0.3);

        let (_, commands) = p
            .take_browser_commands(Some(0), std::time::Duration::from_millis(20))
            .await;
        let actions: Vec<&str> = commands.iter().map(|c| c["action"].as_str().unwrap()).collect();
        assert_eq!(actions, vec!["pause", "seek", "volume"]);
        assert_eq!(commands[1]["value"], 70_000.0);
        assert_eq!(commands[2]["value"], 0.3);
    }

    #[tokio::test]
    async fn seeking_a_tab_that_says_it_cannot_seek_is_refused_before_anything_is_queued() {
        // A live stream: length unknown, so no seekable range. Firefox's MPRIS claims CanSeek anyway,
        // which is the bug this reporting exists to fix.
        let p = plugin().await;
        let (browser, tabs) = parse_browser_report(&report(
            r#"{"tab_id":5,"status":"Playing","site":"live.example","can_seek":false}"#,
        ))
        .unwrap();
        p.ingest_browser(browser, tabs).await;
        let err = p.seek_to("browser:firefox:5", 1000).await.unwrap_err();
        assert!(err.contains("cannot seek"), "{err}");
        let (_, commands) = p
            .take_browser_commands(Some(0), std::time::Duration::from_millis(20))
            .await;
        assert!(commands.is_empty(), "nothing should have been queued: {commands:?}");
    }

    #[test]
    fn a_skip_is_routed_to_the_browsers_own_mpris_player() {
        // Not through the plugin, because these tests share the developer's real session bus and a
        // running browser there would decide the outcome. `skip_route` is the whole decision.
        let bus = ["org.mpris.MediaPlayer2.vlc", "org.mpris.MediaPlayer2.firefox.instance_1_122"]
            .map(String::from);
        assert_eq!(
            skip_route(&bus, "firefox").unwrap(),
            "org.mpris.MediaPlayer2.firefox.instance_1_122"
        );
        // Nothing to route through: said so, with the browser named, rather than failing at D-Bus with
        // "Next is not available now".
        let err = skip_route(&bus, "chromium").unwrap_err();
        assert!(err.contains("MPRIS"), "{err}");
        assert!(err.contains("Chromium"), "{err}");
        // And it never picks a non-browser player, which would skip the user's music instead.
        assert!(skip_route(&[String::from("org.mpris.MediaPlayer2.vlc")], "firefox").is_err());
    }

    #[tokio::test]
    async fn an_unknown_action_on_a_tab_is_refused_with_the_alternatives() {
        let p = plugin().await;
        let (browser, tabs) =
            parse_browser_report(&report(r#"{"tab_id":5,"status":"Playing"}"#)).unwrap();
        p.ingest_browser(browser, tabs).await;
        let err = p.command("browser:firefox:5", "explode").await.unwrap_err();
        assert!(err.contains("play, pause, toggle"), "{err}");
    }

    #[tokio::test]
    async fn a_report_that_has_not_changed_does_not_move_the_position_anchor() {
        // The heartbeat exists to prove the extension is alive. Re-stamping `position_at` on it would
        // tell the phone "you are at 61s, as of now" every 25 seconds, and a paused tab's bar would
        // creep backwards as the phone extrapolated from a fresher anchor.
        let p = plugin().await;
        let body = report(r#"{"tab_id":1,"status":"Paused","position_us":61000000}"#);
        let (browser, tabs) = parse_browser_report(&body).unwrap();
        p.ingest_browser(browser.clone(), tabs.clone()).await;
        let first = p.merge_browser_tabs(vec![])[0].position_at;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        p.ingest_browser(browser, tabs).await;
        assert_eq!(p.merge_browser_tabs(vec![])[0].position_at, first);
    }
}

#[cfg(test)]
mod artwork_tests {
    use super::{artwork, youtube_id};

    #[test]
    fn a_players_own_art_url_wins_over_any_derivation() {
        // Chromium and native players provide this, and it is always better than a guess from the page URL.
        let art = artwork(
            Some("file:///home/u/.cache/album.png"),
            Some("https://www.youtube.com/watch?v=awciNTUNY3w"),
        );
        assert_eq!(art.as_deref(), Some("file:///home/u/.cache/album.png"));
    }

    #[test]
    fn firefox_playing_youtube_still_gets_art() {
        // The case this function exists for: Firefox publishes no `mpris:artUrl` at all, so without the
        // derivation the phone's media card would show a title over blank space.
        let art = artwork(None, Some("https://www.youtube.com/watch?v=awciNTUNY3w&list=RDC4&index=6"));
        assert_eq!(art.as_deref(), Some("https://i.ytimg.com/vi/awciNTUNY3w/hqdefault.jpg"));
    }

    #[test]
    fn an_empty_art_url_is_treated_as_absent() {
        // MPRIS carries the key with an empty string often enough that trusting mere presence would send
        // the phone an empty URL and it would show nothing, with no way to tell why.
        assert_eq!(
            artwork(Some(""), Some("https://youtu.be/awciNTUNY3w")).as_deref(),
            Some("https://i.ytimg.com/vi/awciNTUNY3w/hqdefault.jpg"),
        );
    }

    #[test]
    fn every_youtube_url_shape_yields_the_same_id() {
        for url in [
            "https://www.youtube.com/watch?v=awciNTUNY3w",
            "https://youtube.com/watch?v=awciNTUNY3w&t=30",
            "https://m.youtube.com/watch?list=RD&v=awciNTUNY3w",
            "https://music.youtube.com/watch?v=awciNTUNY3w",
            "https://youtu.be/awciNTUNY3w",
            "https://youtu.be/awciNTUNY3w?t=12",
            "http://www.youtube.com/watch?v=awciNTUNY3w",
        ] {
            assert_eq!(youtube_id(url), Some("awciNTUNY3w"), "{url}");
        }
    }

    #[test]
    fn anything_not_recognisably_a_video_id_yields_nothing() {
        // This string is interpolated into a URL the phone fetches, so the failure has to be `None` and
        // never a plausible-looking URL built from junk.
        for url in [
            "https://www.youtube.com/watch?v=tooshort",
            "https://www.youtube.com/watch?v=waytoolongtobeanid",
            "https://www.youtube.com/watch?v=bad/slash..",
            "https://www.youtube.com/feed/subscriptions",
            "https://vimeo.com/watch?v=awciNTUNY3w",
            "https://notyoutube.com/watch?v=awciNTUNY3w",
            "file:///home/u/song.mp3",
            "",
        ] {
            assert_eq!(youtube_id(url), None, "{url}");
        }
    }

    #[test]
    fn a_local_file_with_no_art_gets_none_rather_than_a_guess() {
        assert_eq!(artwork(None, Some("file:///home/u/music/song.mp3")), None);
        assert_eq!(artwork(None, None), None);
    }
}
