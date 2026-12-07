//! Room control on the phone: the ESP8266's relays, fan, dimmer and AC, plus the LED strip.
//!
//! This exists because the phone's Lights tab could **read** and nothing else. Its own subtitle said so —
//! "the room, read-only" — and `ui/Lights.kt` contained not a single send. The capability was never the
//! missing part: `integration::esp` has spoken to the unit at 192.168.1.20 since 2026-08-19, and
//! `integration::wled` drives the strip. What was missing is exactly this file — nothing carried either of
//! them over the session protocol, so a tab in the phone's bottom bar did nothing at all.
//!
//! ## Two devices, one tab
//!
//! The room is not one appliance:
//!
//! * **The ESP8266** at `esp.host()` owns the mains side — three relays, a four-speed fan, a three-mode
//!   dimmer and an IR blaster for the air conditioner.
//! * **The LED strip** is a separate ESP32-C3 running Orbit Node (which answers WLED's JSON API, so this
//!   code does not care which of the two is on it).
//!
//! They are reported as one state and controlled by one set of ops, because from the phone they are one
//! room. They fail separately, though, and the state says so per device rather than collapsing to a single
//! "lights are broken" — a strip that is unplugged must not make the ceiling light look unreachable.
//!
//! ## Why the actuator ops are not symmetrical
//!
//! `relay` is a **toggle** and `fan`/`dim`/`ac` are **absolute**, and that asymmetry is the hardware's,
//! not a choice made here. See `integration::esp::Command`: the Arduino compares a relay request against
//! its own optocouplers, so "set relay 1 on" is only meaningful if the device reports what it currently
//! is. It does now, via `/api/state`, so [`Command::SetRelay`] works — and this plugin prefers it, falling
//! back to a toggle only when state is unreadable. A toggle issued blind is how a light ends up off when
//! the user asked for on.
//!
//! ## What this plugin will not do
//!
//! **It still has no timer of its own.** The device is a single-core ESP8266 running a web server, an IR
//! blaster and a relay stagger queue on one loop; `docs/archive/RECON.md` §6.6 measured what sustained traffic
//! does to exactly this class of device, and its standing instruction is "poll it gently". So there is no
//! `tokio::time::interval` here and no background task reading the room, and a daemon nobody is watching
//! sends the ESP nothing at all.
//!
//! ## Who does poll it, then
//!
//! The **phone**, and only while its Lights screen is on top. `OrbitRoom.pollWhileOpen` repeats the same
//! `{"op":"get"}` this plugin has always answered, on a `repeatOnLifecycle(RESUMED)` so it stops when the
//! screen closes, when the tab changes and when the app is backgrounded. Asked for in exactly those terms
//! — "please poll the esp when i am on this screen" — and driven from the phone rather than from a timer
//! here because that is what makes "on this screen" enforceable: the daemon cannot know whether anyone is
//! looking, and a daemon-side timer keyed on "a phone is paired" would poll all night.
//!
//! The interval is the phone's ([`OrbitRoom.POLL_MS`], 2 s) and the reasoning is recorded there. What
//! belongs here is what one poll costs the device, measured against it: `/api/state` answers in 16–19 ms
//! and `/api/status` in 16–24 ms (five samples each, 2026-08-23), so a poll occupies the ESP's loop for
//! about 35 ms — **1.75% duty at 2 s**, and free heap did not move from 34.1 KB across the run. For scale,
//! the legacy Android app in `legacy/roomcontrol-android` polled this same device every 5 s *continuously*,
//! foreground or not; this is 2.5× gentler per unit of attention and stops dead when nobody is looking.
//!
//! Reads are also **coalesced** — a tick that arrives while a read is still in flight is dropped rather
//! than queued — so the interval is a ceiling on traffic and not merely its average.
//!
//! ## The strip's *source*, which is the one thing no single field could answer
//!
//! The phone needs one question answered — "what is driving the strip right now" — and before this
//! there was nothing to ask. Three separate subsystems each held a piece: the ambient engine knew
//! whether it was running, `strip.live` knew whether *something* was streaming realtime frames, and
//! the device's own `on` knew whether it was powered at all. None of them is the answer, and two of
//! them are actively misleading on their own:
//!
//! * **"ambient is running" is not "music is driving the strip".** The audio path hands the strip back
//!   after 1.5 s of silence, and either path can spend up to 15 s failing every write to a strip whose
//!   Wi-Fi has stalled. In both cases the engine is running and the strip is showing its *own* effect.
//!   [`crate::ambient::Ambient::live_mode`] is the field that exists for this: a mode, but only while
//!   frames are actually landing.
//! * **"the stream stopped" is not "off".** `wled::HOLD_SECS` is 2 s, after which the strip resumes
//!   whichever effect it was configured with. Stopping ambient therefore leaves the strip *lit*. The
//!   only thing that is off is `{"on": false}`.
//!
//! So [`derive_source`] takes those three facts and returns one id, and it is a pure function with
//! tests because the reasoning is the feature. `source` is what is *true*; `wanted` is what was last
//! asked for; they differ exactly when something has gone wrong, which is when the phone most needs to
//! show both.
//!
//! ## Where the preference lives, and why it is two files
//!
//! `~/.config/orbit/ambient.json` already owns "is ambient wanted, and in which mode", and it has to
//! keep owning it: the supervisor in `main.rs` reads that file every 20 s and it is the authority on
//! whether the lighting should be running at all. A second copy of the same fact would be a second
//! thing to keep in step, and the loser would be the user's lights.
//!
//! What that file cannot express is the difference between the two *non-streaming* sources — strip off
//! versus strip on showing its own effect — because that is not a fact about ambient. That one bit,
//! plus the notification-flash switch, lives in `~/.config/orbit/lights.json`. So: ambient.json is
//! read for `wanted` whenever ambient is enabled, and lights.json only decides which of `off` and
//! `static` was meant when it is not. `orbitctl ambient off` therefore cannot leave the phone showing
//! a stale `wanted`, which a single merged file would have allowed.

use std::sync::Arc;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::ambient::{Ambient, Mode};
use crate::capability::LaptopManifest;
use crate::integration::esp::{Command, Esp};
use crate::integration::light::Light;
use crate::integration::wled::Wled;
use crate::protocol::session::Sessions;

/// How long after an actuation to re-read state.
///
/// The relay queue staggers switching deliberately — inrush on a shared supply is the reason — so reading
/// back immediately reports the state before the change. The device publishes its own stagger figure and
/// `Esp::stagger()` returns it; this is the floor added on top for the read itself to be worth making.
const SETTLE_MS: u64 = 400;

/// The same, for the LED strip.
///
/// Much shorter, because the strip is a separate ESP32-C3 with no relay queue and nothing to stagger — it
/// applies a `/json/state` POST immediately. Charging it the mains stagger made turning the strip on feel
/// as slow as switching a ceiling light, for no reason at all.
const STRIP_SETTLE_MS: u64 = 120;

/// How long after a source change to read the room back.
///
/// Sized against the *engine*, which is the slow part: `screencast::Session::open` deliberately sleeps
/// 700 ms before handing over a node id (Mutter emits the id before the node will accept an output
/// format), and only then does GStreamer start and the first frame land. Reading back sooner reports
/// the old source, which on the phone looks like the tap not having worked.
const SOURCE_SETTLE_MS: u64 = 900;

/// How long the strip gets to answer a state read before it is reported as silent for that read.
///
/// Separate from — and far below — the 8 s `integration::http` gives every read, because the strip is not
/// a device that is either up or down. `orbit-ambient` streams live pixels to it continuously, so its web
/// server is intermittently contended: measured 2026-08-23, its `/json/state` answers in 26 ms at best and
/// 173 ms typically, but spikes of 2.3, 2.7 and 10.0 s were all observed in one minute, and a whole room
/// read was measured at **8068 ms** while the ESP answered every request in 22 ms.
///
/// At the 8 s default that stall is charged to the screen someone is looking at: the relays and the fan
/// freeze for eight seconds because a strip on another sub-screen is busy. That is the opposite of the
/// "update in real time" this poll exists for.
///
/// The trade is stated rather than hidden: a strip that is merely busy is reported as not answering, and
/// the phone renders that as unreachable rather than as off. Chosen below the phone's 2 s poll interval,
/// because a read that outlives its own interval is already pathological, and comfortably above both the
/// healthy and the contended-but-answering figures above. The next tick 2 s later usually gets it, so the
/// visible effect is a brief "not answering" on the strip's own screens rather than a wrong value anywhere.
const STRIP_READ_CAP: std::time::Duration = std::time::Duration::from_millis(1_500);

/// How long a stagger reading is trusted before asking the device again.
///
/// The stagger is a configured value that changes when someone calls `/api/setStagger`, which is to say
/// almost never. Re-reading it per command cost an HTTP round trip to a single-core device on every tap,
/// so it is cached — and the cache is *why* fast tapping is now cheap rather than merely tolerated.
const STAGGER_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// The source list the phone renders, in order, as `(id, label)`.
///
/// A table rather than five `push`es, because the order is part of the contract — the phone renders it
/// as a list and does not sort — and because `id` is a wire value the Kotlin matches on. Ordered least
/// to most active, which is the order somebody scanning a list expects.
const SOURCES: &[(&str, &str)] = &[
    ("off", "Off"),
    ("static", "Static colour"),
    ("music-perimeter", "Music — whole strip"),
    ("music-edge", "Music — edges"),
    ("music-spectrum", "Music — by frequency"),
    ("screen", "Follow screen"),
];

/// Where the two preferences this file owns are kept. See the module note on why it is not ambient.json.
fn prefs_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    base.join("orbit/lights.json")
}

/// Read one field, tolerating everything. Missing file, unparseable file, missing key — all the same
/// answer, because none of them is worth failing a room read over.
fn read_pref(key: &str) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(prefs_path()).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v.get(key).cloned()
}

/// Merge one field into the file, keeping every other field.
///
/// Read-modify-write rather than overwrite, so the two independent preferences in here cannot clobber
/// each other, and via a temp file and a rename so a crash mid-write cannot leave a half-written file
/// that parses as something else. Same discipline as `main.rs`'s ambient pref.
fn write_pref(key: &str, value: serde_json::Value) {
    let p = prefs_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut obj = std::fs::read_to_string(&p)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    obj.insert(key.to_string(), value);
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::Value::Object(obj).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// The source the user last chose, as persisted. `None` if nothing has ever been selected.
///
/// Public for the suspend/lock handler: after a resume, or after the screen has been locked and Mutter
/// has torn down the capture session, the thing to put back is what the user *asked for* — not whatever
/// the strip happens to be showing, which by then is nothing.
pub fn recall_wanted_source() -> Option<String> {
    read_pref("wanted").and_then(|v| v.as_str().map(str::to_string))
}

/// Whether notification flashes are allowed, as last persisted. Defaults to on.
///
/// Public because `main.rs` restores it into [`Light`] at startup — the same shape as every other
/// remembered preference in this daemon, and for the same reason: a daemon restart that silently
/// changes a setting is the fault that is never reported because nobody connects the two.
pub fn recall_notify_flash() -> bool {
    read_pref("notify_flash").and_then(|v| v.as_bool()).unwrap_or(true)
}

/// Persist the notification-flash switch. The other half of [`recall_notify_flash`], public for the
/// same reason: the D-Bus and HTTP surfaces set the same preference the phone does, and a preference
/// that is only remembered when the phone was the one to change it is the fault this exists to avoid.
pub fn remember_notify_flash(on: bool) {
    write_pref("notify_flash", serde_json::Value::Bool(on));
}

/// The source id for a mode. The other half of [`mode_for_source`].
pub fn source_for_mode(m: Mode) -> &'static str {
    match m {
        Mode::Perimeter => "music-perimeter",
        Mode::EdgeVu => "music-edge",
        Mode::Spectrum => "music-spectrum",
        Mode::Screen => "screen",
    }
}

/// The mode a source id selects, or `None` for the two that do not run the engine at all.
fn mode_for_source(id: &str) -> Option<Mode> {
    match id {
        "music-perimeter" => Some(Mode::Perimeter),
        "music-edge" => Some(Mode::EdgeVu),
        "music-spectrum" => Some(Mode::Spectrum),
        "screen" => Some(Mode::Screen),
        _ => None,
    }
}

/// What is **actually** driving the strip, from the three facts that between them decide it.
///
/// Pure, and tested, because this is the whole of the source model — see the module note for why each
/// argument is necessary and why none of them is sufficient.
///
/// `"unknown"` rather than a guess when the strip did not answer: `off` and `static` differ only in the
/// device's own `on`, and reporting either without having read it would be inventing the one bit the
/// caller asked for. A streaming mode is still reported in that case, and correctly — realtime frames
/// go out over UDP and do not need the HTTP server that just failed to answer.
pub fn derive_source(
    live: Option<Mode>,
    strip_answered: bool,
    strip_on: Option<bool>,
) -> &'static str {
    if let Some(m) = live {
        return source_for_mode(m);
    }
    if !strip_answered {
        return "unknown";
    }
    match strip_on {
        Some(false) => "off",
        // Answered and on — or answered without saying, which on a device that answered means it is
        // there and lit by its own effect. `static` is the honest name for "the strip's own state".
        _ => "static",
    }
}

/// The persisted preference, which may differ from what is true.
///
/// ambient.json wins whenever it says the lighting is enabled, so a `orbitctl ambient off` cannot
/// leave the phone showing `wanted: "music-edge"` for ever. `stored` only ever decides between the two
/// sources ambient.json has no way to express.
pub fn derive_wanted(ambient_on: bool, ambient_mode: Mode, stored: Option<&str>) -> String {
    if ambient_on {
        return source_for_mode(ambient_mode).to_string();
    }
    match stored {
        Some("off") => "off".to_string(),
        // Anything else — never set, or a streaming id left over from before ambient was switched off
        // by another route — reads as `static`. Deliberately not "off": claiming the user wants the
        // strip powered down on the strength of a stale field would turn a disagreement into a dark
        // room.
        _ => "static".to_string(),
    }
}

/// The one [`LightsPlugin`], reachable from outside the plugin.
///
/// Set once, at registration, by [`set_announcer`]. It exists so that code which changes the room but is
/// not this plugin — the D-Bus `EspCommand` that `orbitctl` and the GNOME popup use, and the laptop
/// speaker relaying a voice command from the hub — can tell the phone without each needing its own copy
/// of the five handles a room read takes.
static ANNOUNCER: std::sync::OnceLock<Arc<LightsPlugin>> = std::sync::OnceLock::new();

/// Register the plugin as the room announcer. Called once from `main`; a second call is ignored.
pub fn set_announcer(plugin: Arc<LightsPlugin>) {
    let _ = ANNOUNCER.set(plugin);
}

/// The room changed somewhere the phone did not see. Read it and push it, once the mains side settles.
///
/// ## Why this exists
///
/// The daemon pushed room state to the phone in exactly two cases, and **both were started by the
/// phone**: answering its poll, and confirming a command it had just sent. A change from anywhere else —
/// a voice command on the hub, `orbitctl`, the GNOME popup — reached the phone only on its next poll.
/// `OrbitRoom.POLL_MS` measures that end to end at **2 to 3.5 seconds**, and that was the lag the user
/// described as the phone being slow to sync.
///
/// Now any of those callers announces the change and the phone hears about it over the existing link
/// in tens of milliseconds, plus the settle. The phone's 2 s poll stays, as the backstop for the only
/// changes nothing here can see: a wall switch, or the ESP's own web page.
///
/// No phone-side change was needed. `OrbitRoom.onPacket` applies any `state` packet whether it asked
/// for one or not, and reconciles control by control, so a push landing mid-tap does not undo a
/// pending guess.
///
/// ## Two pushes, not one
///
/// The first version waited `SETTLE_MS` plus the whole relay stagger before reading — measured at
/// **1900 ms** — which made the push barely better than the poll it was meant to replace. The stagger
/// only matters when *several* relays change: "everything off" switches three of them ~1.5 s apart. A
/// single light settles far sooner, because the Arduino's mains sense reports a relay within about
/// 150 ms of it moving.
///
/// So there is an early push at `SETTLE_MS`, which is already correct for the common single change,
/// and a confirming push after the stagger, which catches a multi-relay change finishing. The phone
/// reconciles per control, so the second push changes nothing when the first was already right.
pub fn announce_room_change() {
    let Some(p) = ANNOUNCER.get().cloned() else { return };
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(SETTLE_MS)).await;
        let early = LightsPlugin::push_to(&p.peers, &p.esp, &p.wled, &p.light, &p.ambient).await;
        let stagger = p.stagger_ms().await;
        tokio::time::sleep(std::time::Duration::from_millis(stagger)).await;
        let confirm = LightsPlugin::push_to(&p.peers, &p.esp, &p.wled, &p.light, &p.ambient).await;
        // Info, not debug: unlike the poll-driven push this fires only on a real change, and "did the
        // phone get told" is the whole question when someone reports the phone lagging.
        tracing::info!(
            phones = early.max(confirm),
            early_ms = SETTLE_MS,
            confirm_ms = SETTLE_MS + stagger,
            "the room changed elsewhere; pushed it to the phone"
        );
    });
}

pub struct LightsPlugin {
    esp: Arc<Esp>,
    wled: Arc<Wled>,
    /// The light abstraction, for the notification-flash switch it owns.
    ///
    /// `Option` for the same reason `peers` is: this plugin is constructible without a light stack and
    /// still answers everything about the ESP. `wled` is kept alongside it rather than reached through
    /// it, because every strip call here is a JSON-API call and `Light` deliberately hides which
    /// backend is live.
    light: Option<Arc<Light>>,
    /// The ambient engine, so a source can be selected and — more importantly — *reported*.
    ambient: Option<Arc<Ambient>>,
    /// The link. `None` in tests and in any construction that has no session layer, in which case this
    /// plugin still answers `snapshot` and simply has nobody to push to.
    peers: Option<Arc<Sessions>>,
    /// Cached `(stagger_ms, read_at)` — see [`stagger_ms`].
    stagger: tokio::sync::RwLock<Option<(u64, std::time::Instant)>>,
    /// Held for the duration of a state read, so overlapping reads coalesce instead of stacking.
    ///
    /// `Arc` because the read is spawned and therefore cannot borrow `self` — see [`Plugin::on_packet`].
    /// Its value is `()`: nothing is being protected, the lock *is* the signal. `try_lock` failing means
    /// "a read is already happening", and the right answer to that is to drop this tick, not to wait for
    /// it — a waiter would turn a slow device into a growing backlog of requests to a slow device.
    reading: Arc<tokio::sync::Mutex<()>>,
}

/// Name the implemented slots in a WLED effect or palette list, keeping the device's own indices.
///
/// Pulled out as a free function purely so the rule can be tested: the device serves `RSVD` for every slot
/// it reserves but does not implement, and **the surviving entries must keep their original index**. A
/// filter that reindexed would remap every effect silently — the strip would light up, just never with what
/// was asked for, which is the hardest kind of bug to notice.
fn named_slots(list: Option<&serde_json::Value>) -> Vec<serde_json::Value> {
    list.and_then(|j| j.as_array())
        .map(|a| {
            a.iter()
                .enumerate()
                .filter_map(|(i, n)| {
                    let name = n.as_str()?;
                    if name == "RSVD" || name.is_empty() {
                        return None;
                    }
                    Some(serde_json::json!({ "id": i, "name": name }))
                })
                .collect()
        })
        .unwrap_or_default()
}

impl LightsPlugin {
    pub fn new(
        esp: Arc<Esp>,
        wled: Arc<Wled>,
        peers: Option<Arc<Sessions>>,
        light: Option<Arc<Light>>,
        ambient: Option<Arc<Ambient>>,
    ) -> Self {
        Self {
            esp,
            wled,
            light,
            ambient,
            peers,
            stagger: tokio::sync::RwLock::new(None),
            reading: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// The source block the phone renders: what is running, what was asked for, and the whole list
    /// with a reason against anything that cannot run.
    ///
    /// `strip_on` is passed in rather than re-read, so this cannot disagree with the `strip` object it
    /// is merged into — two reads of a device that stalls one request in three would eventually
    /// contradict each other inside a single packet.
    async fn source_block(
        wled: &Wled,
        light: &Option<Arc<Light>>,
        ambient: &Option<Arc<Ambient>>,
        strip_answered: bool,
        strip_on: Option<bool>,
    ) -> serde_json::Value {
        let live = ambient.as_ref().and_then(|a| a.live_mode());
        let source = derive_source(live, strip_answered, strip_on);
        let wanted = derive_wanted(
            crate::recall_ambient_pref() == Some(true),
            crate::recall_ambient_mode(),
            read_pref("wanted").and_then(|v| v.as_str().map(str::to_string)).as_deref(),
        );

        // One reason, shared by every entry, when the strip itself is the problem: nothing in this
        // list can run without it, and five copies of the same sentence is not five pieces of
        // information.
        //
        // **Not vetoed when frames are landing, and that exception was found on hardware.** With
        // screen mode streaming at 20 fps to the real strip, its `/json/state` stopped answering
        // inside the 1.5 s cap — measured, and it did not answer inside 8 s either — because the
        // ESP32-C3's web server is contended by the very frames that prove the strip is fine. The
        // list then read "Follow screen — unavailable" with an asterisk next to it marking it as the
        // thing currently running. `Wled::status` already draws this distinction (reachable is
        // judged by name resolution, not by HTTP, precisely so a busy strip is not called absent);
        // this is the same rule applied to availability. If we are driving it, it is available.
        let strip_gone = (!strip_answered && live.is_none()).then(|| {
            format!(
                "the strip at {} is not answering. Its Wi-Fi stalls about one request in three, so \
                 this may clear on the next poll.",
                wled.host()
            )
        });
        let audio_gone = match ambient {
            None => Some("this daemon has no ambient engine".to_string()),
            Some(a) => a.audio_unavailable(),
        };
        let screen_gone = match ambient {
            None => Some("this daemon has no ambient engine".to_string()),
            Some(a) => a.screen_unavailable().await,
        };

        let sources: Vec<serde_json::Value> = SOURCES
            .iter()
            .map(|(id, label)| {
                let reason = strip_gone.clone().or_else(|| match *id {
                    "music-perimeter" | "music-edge" | "music-spectrum" => audio_gone.clone(),
                    "screen" => screen_gone.clone(),
                    // `off` and `static` are a single JSON POST to a strip that has just answered
                    // one, so there is nothing left to be unavailable about.
                    _ => None,
                });
                serde_json::json!({
                    "id": id,
                    "label": label,
                    "available": reason.is_none(),
                    "reason": reason,
                })
            })
            .collect();

        serde_json::json!({
            "source": source,
            "wanted": wanted,
            "sources": sources,
            "notify_flash": light
                .as_ref()
                .map(|l| l.notify_flash_enabled())
                .unwrap_or_else(recall_notify_flash),
        })
    }

    /// The source block on its own, for callers that are not building a room packet — the D-Bus
    /// method, the HTTP route and `orbitctl light sources`.
    ///
    /// Reads the strip itself, unlike [`source_block`], because there is no surrounding read to stay
    /// consistent with. One extra HTTP round trip on an explicit request, never on the phone's poll.
    ///
    /// [`source_block`]: LightsPlugin::source_block
    pub async fn source_report(
        wled: &Wled,
        light: &Option<Arc<Light>>,
        ambient: &Option<Arc<Ambient>>,
    ) -> serde_json::Value {
        let strip = Self::strip_state(wled).await;
        let on = strip.as_ref().and_then(|s| s.get("on")).and_then(|v| v.as_bool());
        Self::source_block(wled, light, ambient, strip.is_some(), on).await
    }

    /// Select a source. The whole mapping from an id to what actually has to happen.
    ///
    /// Ordering is deliberate in both directions and neither is arbitrary:
    ///
    /// * Stopping ambient comes **before** touching the strip's power, so the last realtime frame is
    ///   already gone when `{"on": false}` lands. The other order leaves an engine streaming at a
    ///   strip it has just been told to switch off, and on the realtime path the stream wins — the
    ///   strip would come back on by itself within a frame.
    /// * Turning the strip **on** comes before starting the engine, for the mirror-image reason: a
    ///   `{"on": true}` POST that arrives mid-stream is competing with 20 frames a second for a
    ///   single-core web server, and this way it does not have to.
    ///
    /// The preference is written *after* the action succeeds, so a source that cannot start is not
    /// remembered as the thing to restore on the next daemon start — the same rule `ambient_start`
    /// already follows, and for the same reason: otherwise every restart retries a known failure.
    pub async fn apply_source(
        wled: &Wled,
        ambient: &Option<Arc<Ambient>>,
        id: &str,
    ) -> Result<(), String> {
        let known = SOURCES.iter().any(|(s, _)| *s == id);
        if !known {
            return Err(format!(
                "unknown source {id:?}; try one of: {}",
                SOURCES.iter().map(|(s, _)| *s).collect::<Vec<_>>().join(", ")
            ));
        }
        let power = |on: bool| async move {
            wled.json_post("/json/state", serde_json::json!({ "on": on })).await
        };

        match mode_for_source(id) {
            None => {
                if let Some(a) = ambient {
                    // Awaited, not fired and forgotten: `stop` now waits for the engine to be gone,
                    // and the power change below is only correct once it is.
                    a.stop().await;
                }
                crate::remember_ambient_pref(
                    false,
                    ambient.as_ref().map(|a| a.mode()).unwrap_or_default(),
                );
                power(id != "off").await?;
                write_pref("wanted", serde_json::Value::String(id.to_string()));
                Ok(())
            }
            Some(mode) => {
                let a = ambient
                    .as_ref()
                    .ok_or("this daemon has no ambient engine, so it cannot drive the strip")?;
                // Powered first — a strip that is off shows nothing, and realtime frames arriving at
                // an off strip are the most confusing possible failure: everything reports success
                // and the wall stays dark. Failure here is not fatal, because the UDP path does not
                // need the HTTP server that just refused, so it is logged and the engine still runs.
                if let Err(e) = power(true).await {
                    tracing::info!(
                        "could not confirm the strip is powered before streaming to it: {e}"
                    );
                }
                // `switch_mode` rather than `set_mode`: crossing between the audio and screen
                // families has to restart capture, and this is the only method that knows that.
                a.switch_mode(mode).await?;
                if !a.is_running() {
                    a.start().await?;
                }
                crate::remember_ambient_pref(true, mode);
                write_pref("wanted", serde_json::Value::String(id.to_string()));
                Ok(())
            }
        }
    }

    /// The device's own stagger, in milliseconds, cached for [`STAGGER_TTL`].
    ///
    /// The device publishes it in **decaseconds**. Preferring its figure over a constant means someone who
    /// raises it via `/api/setStagger` is obeyed rather than out-waited; caching it means that preference
    /// does not cost a round trip per command.
    async fn stagger_ms(&self) -> u64 {
        {
            let cached = self.stagger.read().await;
            if let Some((ms, at)) = *cached {
                if at.elapsed() < STAGGER_TTL {
                    return ms;
                }
            }
        }
        let ms = self.esp.status().await.stagger_ds.unwrap_or(0) as u64 * 100;
        *self.stagger.write().await = Some((ms, std::time::Instant::now()));
        ms
    }

    /// Send the current room state to the phone.
    ///
    /// Over borrowed handles rather than `&self`, and that is not a style choice: a spawned task cannot
    /// borrow `self`, and both the post-actuation settle and the phone's polling read are now spawned
    /// rather than run inside the session read loop (see [`Plugin::on_packet`]). Every field it needs is
    /// already an `Arc`, so this costs three clones at the call site and nothing else. There is
    /// deliberately no `&self` wrapper: one existed, nothing called it, and a second way in would be a
    /// second thing to keep in step.
    async fn push_to(
        peers: &Option<Arc<Sessions>>,
        esp: &Esp,
        wled: &Wled,
        light: &Option<Arc<Light>>,
        ambient: &Option<Arc<Ambient>>,
    ) -> usize {
        let Some(peers) = peers else { return 0 };
        let body = Self::read_room(esp, wled, light, ambient).await;
        peers
            .broadcast(crate::protocol::Packet::Plugin {
                plugin: "lights".into(),
                body: serde_json::json!({ "op": "state", "room": body }),
            })
            .await
    }

    /// The strip's effect and palette names, indexed as the device numbers them.
    ///
    /// ## Why the reserved slots are kept
    ///
    /// The device serves 103 effect names, of which most are the literal string `RSVD`: Orbit Node
    /// implements a subset of WLED's effects but **preserves WLED's numbering**, so `fx` 42 is Fireworks on
    /// both. The placeholders are therefore load-bearing — dropping them and reindexing would silently
    /// remap every effect. They are filtered out *by name* here and their original index travels with each
    /// surviving entry as its id.
    ///
    /// Fetched on request rather than cached at startup: the lists change only when the firmware does, but
    /// the firmware is now updated over the air, so a cache would outlive its truth with no way to notice.
    async fn strip_catalogue(wled: &Wled) -> Option<serde_json::Value> {
        // Both under one cap and in parallel: the strip's web server is contended while ambient streams
        // pixels at it, and two sequential reads cost the sum of two worst cases.
        let both = tokio::time::timeout(STRIP_READ_CAP, async {
            // `tokio::join!`, matching what this file already uses for the ESP-and-strip read rather than
            // pulling in a second combinator library for the same job.
            tokio::join!(wled.json_get("/json/eff"), wled.json_get("/json/pal"))
        });
        let (eff, pal) = match both.await {
            Ok(pair) => pair,
            Err(_) => {
                tracing::info!(ms = STRIP_READ_CAP.as_millis(), "strip catalogue timed out");
                return None;
            }
        };
        if let Err(e) = &eff {
            tracing::info!("strip /json/eff failed: {e}");
        }
        if let Err(e) = &pal {
            tracing::info!("strip /json/pal failed: {e}");
        }
        let named = |v: Result<serde_json::Value, _>| -> Vec<serde_json::Value> {
            named_slots(v.ok().as_ref())
        };
        let (effects, palettes) = (named(eff), named(pal));
        tracing::info!(
            effects = effects.len(),
            palettes = palettes.len(),
            "strip catalogue read"
        );
        Some(serde_json::json!({ "effects": effects, "palettes": palettes }))
    }

    /// Read the strip's own view of itself.
    ///
    /// Over HTTP rather than inferred from what we last sent it: the strip has a physical knob and a web
    /// UI, so what the daemon last streamed is not authority on its brightness. `None` when it does not
    /// answer, which the phone renders as unreachable rather than as off.
    ///
    /// Bounded by [`STRIP_READ_CAP`], separately from the 8 s every HTTP read here gets — see that
    /// constant for the measurement that made it necessary.
    async fn strip_state(wled: &Wled) -> Option<serde_json::Value> {
        let read = tokio::time::timeout(STRIP_READ_CAP, wled.json_get("/json/state"));
        let info = match read.await {
            Ok(r) => r.ok()?,
            Err(_) => {
                tracing::debug!(
                    ms = STRIP_READ_CAP.as_millis(),
                    "the strip did not answer within the cap; reporting it as silent for this read"
                );
                return None;
            }
        };
        // The first segment is the whole strip in this installation (start 0, stop 99), so its fields *are*
        // the strip's: effect, palette, colour, speed and intensity all live there rather than at the top
        // level. Reading `seg[0]` rather than assuming means a future multi-segment layout degrades to
        // "reports the first segment" instead of reporting nothing.
        let seg = info.get("seg").and_then(|v| v.as_array()).and_then(|a| a.first());
        let seg_num = |k: &str| seg.and_then(|s| s.get(k)).and_then(|v| v.as_u64());
        // `col[0]` is the primary colour, as [r, g, b].
        let primary = seg
            .and_then(|s| s.get("col"))
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_array())
            .map(|rgb| {
                rgb.iter()
                    .take(3)
                    .map(|c| c.as_u64().unwrap_or(0))
                    .collect::<Vec<_>>()
            })
            .filter(|v| v.len() == 3);
        Some(serde_json::json!({
            "on": info.get("on").and_then(|v| v.as_bool()),
            "brightness": info.get("bri").and_then(|v| v.as_u64()),
            "effect": seg_num("fx"),
            "palette": seg_num("pal"),
            "speed": seg_num("sx"),
            "intensity": seg_num("ix"),
            "color": primary,
            // True while the daemon is streaming pixels at it. The phone needs this: an effect chosen while
            // ambient is live is overwritten frame by frame, so the UI has to be able to say so rather than
            // letting someone pick an effect that visibly does nothing.
            "live": info.get("live").and_then(|v| v.as_bool()),
        }))
    }

    /// Both devices' state, as the phone reads it. The body of [`Plugin::snapshot`], over borrowed
    /// handles so it can be reached from a spawned task — see [`push_to`].
    ///
    /// ## Two devices, concurrently; one device, in order
    ///
    /// The three reads used to run one after another, so the packet took as long as their **sum**. That
    /// was invisible until the phone started polling and then it was the dominant cost, because the two
    /// devices have nothing like the same behaviour. Measured 2026-08-23, 20 samples each, laptop to
    /// device:
    ///
    /// | device | min | median | max |
    /// |---|---|---|---|
    /// | ESP8266 `/api/state` | 13 ms | **22 ms** | 72 ms |
    /// | strip `/json/state` | 26 ms | **173 ms** | 815 ms, and 10 s observed |
    ///
    /// The strip is the slow one and it is slow for a reason that is not going away: `orbit-ambient`
    /// streams live pixels to it (`live: true` in its own state), roughly a connection a second, so its
    /// web server is contended. A whole room read was measured at **8068 ms** — the full
    /// `integration::http` timeout — with the ESP answering in 22 ms throughout.
    ///
    /// So the ESP pair and the strip are joined rather than sequenced: the relays and the fan, which are
    /// what the screen someone is looking at actually shows, are never behind a strip nobody asked about.
    ///
    /// The ESP's own two reads stay **sequential inside that join**, deliberately. They are 35 ms
    /// together, so there is nothing to win, and `ESP8266WebServer` is single-threaded on a core that is
    /// also running an IR blaster and the relay stagger queue — firing two requests at it at once to save
    /// 20 ms would be spending the exact budget the module note is about.
    async fn read_room(
        esp: &Esp,
        wled: &Wled,
        light: &Option<Arc<Light>>,
        ambient: &Option<Arc<Ambient>>,
    ) -> serde_json::Value {
        let ((state, status), strip) = tokio::join!(
            async {
                let state = esp.state().await;
                let status = esp.status().await;
                (state, status)
            },
            Self::strip_state(wled),
        );

        // ── the source block goes in two places, and that is deliberate ──────────────────────
        //
        // It is merged **into** `strip` because from the phone it is a property of the strip and the
        // screen renders one card. But `strip` is `null` whenever the device's HTTP server did not
        // answer, and measuring against the real strip showed that is not the rare case it looks
        // like: with the engine streaming at 20 fps the ESP32-C3's web server is contended by our own
        // frames, and `/json/state` stopped answering inside the 1.5 s cap — and inside 8 s. So
        // `strip` is null *exactly while something is running*, which is exactly when a source
        // selector needs to say what.
        //
        // Changing what `strip: null` means was the other option and it is worse: every field the
        // phone already reads would become "present but null", and a `null` power flag rendering as
        // off is a silent wrong answer rather than a visible missing one.
        //
        // So the same computed value is also published as a sibling. One value, formatted once, so
        // the two cannot disagree; `strip_source` is the one that is always there. It costs about
        // 350 bytes a poll, which is accounted for in `cost()`.
        let strip_answered = strip.is_some();
        let strip_on = strip
            .as_ref()
            .and_then(|s| s.get("on"))
            .and_then(|v| v.as_bool());
        let block = Self::source_block(wled, light, ambient, strip_answered, strip_on).await;
        let strip = match strip {
            Some(serde_json::Value::Object(mut o)) => {
                if let Some(extra) = block.as_object() {
                    o.extend(extra.clone().into_iter());
                }
                Some(serde_json::Value::Object(o))
            }
            other => other,
        };

        serde_json::json!({
            // Per device, so one being asleep does not hide the other. `null` means "did not answer",
            // which is not the same as off and must not render as off.
            "esp": state.as_ref().map(|s| serde_json::json!({
                "relays": s.relays,
                "fan": s.fan_speed,
                "dim": s.dim_mode,
                // Whether the device *measured* this or is reporting what it last intended. Carried
                // through rather than flattened away, because the phone should show the difference: an
                // intended state is a claim that survives someone flipping a wall switch, and a measured
                // one is a fact. `StateSource::Intended` is the conservative reading the firmware gets
                // when it does not say which it is.
                "measured": s.source == crate::integration::esp::StateSource::Measured,
            })),
            "esp_host": esp.host(),
            "esp_reachable": status.reachable,
            "strip": strip,
            // The same object as the five fields inside `strip`, published where a silent strip
            // cannot take it away. See the note above.
            "strip_source": block,
            "strip_host": wled.host(),
        })
    }

    /// Read the room and push it, unless a read is already in flight.
    ///
    /// The coalescing is the whole function. Now that the phone polls this while its Lights screen is
    /// open, a device that has gone slow — or away, at [`crate::integration::http`]'s 8 s per-request
    /// timeout — would otherwise accumulate one outstanding read per tick, all of them queued against the
    /// single-core device that is already struggling. Dropping the tick is the correct answer: the next
    /// one is 2 s away and carries the same information.
    async fn read_and_push(
        peers: Option<Arc<Sessions>>,
        esp: Arc<Esp>,
        wled: Arc<Wled>,
        light: Option<Arc<Light>>,
        ambient: Option<Arc<Ambient>>,
        gate: Arc<tokio::sync::Mutex<()>>,
    ) {
        let Ok(_held) = gate.try_lock() else {
            tracing::debug!("a room read is already in flight; dropping this one");
            return;
        };
        let started = std::time::Instant::now();
        Self::push_to(&peers, &esp, &wled, &light, &ambient).await;
        // At debug, not info: this fires every [`OrbitRoom.POLL_MS`] while someone has the Lights screen
        // open, so at info it would bury the log. It exists because "is the phone actually polling, and
        // what is it costing the device" is otherwise unanswerable without a packet capture — which is
        // exactly the question that came up while this was being built, and CAP_NET_RAW was not available.
        // `ORBIT_LOG=info,orbitd::plugin::lights=debug` turns it on.
        tracing::debug!(ms = started.elapsed().as_millis(), "read the room and pushed it");
    }

    /// Apply one command and report what happened, in the phone's vocabulary.
    ///
    /// Errors are returned as text rather than swallowed. A relay that refuses is the one case where
    /// silence is worst: the user pressed a light switch and nothing moved, and the reason ("the device
    /// does not report state, so an absolute set cannot be honoured") is actionable.
    async fn apply(&self, body: &serde_json::Value) -> Result<(), String> {
        let u = |k: &str| body.get(k).and_then(|v| v.as_u64());
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("");

        match op {
            // Absolute where the hardware allows it, toggle only as a fallback. See the module note.
            "relay" => {
                let relay = u("relay").ok_or("relay needs a relay number 1–3")? as u8;
                match body.get("on").and_then(|v| v.as_bool()) {
                    Some(on) => match self.esp.send(Command::SetRelay { relay, on }).await {
                        Ok(()) => Ok(()),
                        // The device may still refuse an absolute set on older firmware. A toggle is a
                        // worse answer but a better one than nothing, and the log says which happened.
                        Err(e) => {
                            tracing::info!("absolute relay set refused ({e}); falling back to a toggle");
                            self.esp.send(Command::ToggleRelay { relay }).await
                        }
                    },
                    None => self.esp.send(Command::ToggleRelay { relay }).await,
                }
            }
            "fan" => {
                let speed = u("speed").ok_or("fan needs a speed 0–4")? as u8;
                if speed > 4 {
                    return Err("fan speed is 0–4".into());
                }
                self.esp.send(Command::FanSpeed { speed }).await
            }
            "dim" => {
                let mode = u("mode").ok_or("dim needs a mode 0–2")? as u8;
                if mode > 2 {
                    return Err("dimmer mode is 0–2".into());
                }
                self.esp.send(Command::DimMode { mode }).await
            }
            "ac" => {
                let button = u("button").ok_or("ac needs a button 0–11")? as u8;
                if button > 11 {
                    return Err("ac button is 0–11".into());
                }
                self.esp.send(Command::AcButton { button }).await
            }
            "strip" => {
                // Two independent fields, either or both. Brightness without `on` is deliberately allowed:
                // it is how a user turns the strip up from the phone without first thinking about whether
                // it is on.
                let mut patch = serde_json::Map::new();
                if let Some(on) = body.get("on").and_then(|v| v.as_bool()) {
                    patch.insert("on".into(), serde_json::Value::Bool(on));
                }
                if let Some(bri) = u("brightness") {
                    if bri > 255 {
                        return Err("brightness is 0–255".into());
                    }
                    patch.insert("bri".into(), serde_json::Value::from(bri));
                }

                // Segment fields, gathered separately: effect, palette, colour, speed and intensity all
                // live on `seg[0]` rather than at the top level, and WLED's JSON API merges a partial
                // segment object — so sending only what changed leaves the rest alone. Sending a whole
                // segment would reset whatever the caller did not think to include.
                let mut seg = serde_json::Map::new();
                if let Some(fx) = u("effect") {
                    // Not range-checked against the effect list here: the device rejects an unknown id
                    // itself, and hardcoding a count would go stale the next time the firmware gains one.
                    seg.insert("fx".into(), serde_json::Value::from(fx));
                }
                if let Some(pal) = u("palette") {
                    seg.insert("pal".into(), serde_json::Value::from(pal));
                }
                for (key, field) in [("speed", "sx"), ("intensity", "ix")] {
                    if let Some(v) = u(key) {
                        if v > 255 {
                            return Err(format!("{key} is 0–255"));
                        }
                        seg.insert(field.into(), serde_json::Value::from(v));
                    }
                }
                if let Some(rgb) = body.get("color").and_then(|v| v.as_array()) {
                    if rgb.len() != 3 || rgb.iter().any(|c| c.as_u64().map_or(true, |n| n > 255)) {
                        return Err("color needs three values, each 0–255".into());
                    }
                    // Nested one level deeper than it looks: `col` is a list of up to three colours and
                    // only the primary is being set, so it is `[[r,g,b]]` and not `[r,g,b]`. Getting that
                    // wrong sets the strip black without erroring.
                    seg.insert(
                        "col".into(),
                        serde_json::json!([rgb.iter().map(|c| c.as_u64().unwrap_or(0)).collect::<Vec<_>>()]),
                    );
                }
                if !seg.is_empty() {
                    // `id: 0` names the segment being patched. Without it WLED applies the fields to
                    // whichever segment is currently selected, which is not necessarily this one.
                    seg.insert("id".into(), serde_json::Value::from(0u64));
                    patch.insert("seg".into(), serde_json::json!([seg]));
                }

                if patch.is_empty() {
                    return Err(
                        "strip needs at least one of: on, brightness, effect, palette, color, speed, \
                         intensity"
                            .into(),
                    );
                }
                self.wled
                    .json_post("/json/state", serde_json::Value::Object(patch))
                    .await
            }

            // What is driving the strip. See `apply_source` for the mapping and `derive_source` for
            // how the answer is read back — the two are deliberately separate, because "what I asked
            // for" and "what is true" are different questions and this plugin reports both.
            "source" => {
                let id = body
                    .get("source")
                    .and_then(|v| v.as_str())
                    .ok_or("source needs a source id")?;
                Self::apply_source(&self.wled, &self.ambient, id).await
            }

            // The notification-flash switch. A gate on `Light::flash`, not a new behaviour — see the
            // doc comment there for what is and is not visible while the strip is being streamed to.
            "notify_flash" => {
                let on = body
                    .get("on")
                    .and_then(|v| v.as_bool())
                    .ok_or("notify_flash needs on: true or false")?;
                if let Some(l) = &self.light {
                    l.set_notify_flash(on);
                }
                remember_notify_flash(on);
                Ok(())
            }
            other => Err(format!("unknown op '{other}'")),
        }
    }
}

#[async_trait::async_trait]
impl Plugin for LightsPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "lights",
            display_name: "Room and lights",
            description: "The ESP8266's relays, fan, dimmer and air conditioner, plus the LED \
                          strip's power and brightness. Read and controlled from the phone.",
            link_requirement: None,
            requires: &[
                "an ESP8266 running the room firmware, reachable over HTTP",
                "optionally an LED strip answering WLED's JSON API",
            ],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Idle is still a true zero, and that is the point of driving the poll from the phone: with no
        // Lights screen open this plugin has no timer, no task and nothing on the wire. See the module
        // note.
        //
        // Active means "while the phone's Lights screen is on top", which is the only time anything is
        // periodic. One round is a `get` (~70 B) plus a `state` carrying both devices (~270 B of JSON)
        // plus the source block twice over (~700 B — five sources with labels and reasons, published
        // both inside `strip` and beside it; see `read_room` for why both), so ~1040 B every 2 s =
        // 1800 rounds/hour ≈ 1.9 MB/hour. Declared rather than left at zero
        // because a poll that is invisible to the cost report is exactly how "poll it gently" stops
        // being checkable — and the phone's own byte counter overrides this figure with the measured one
        // when it has been up long enough for a rate to mean anything (`Registry::cost_report`).
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 1_900_000,
            laptop_rss_bytes: 0,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Degraded rather than Unavailable when the ESP is silent: the strip half may still work, and a
        // tab that reports itself unavailable because one of two devices is asleep is lying about the
        // other one.
        let esp_ok = self.esp.state().await.is_some();
        let strip_ok = Self::strip_state(&self.wled).await.is_some();
        match (esp_ok, strip_ok) {
            (true, _) => PluginState::Ready,
            (false, true) => PluginState::Degraded {
                reason: format!(
                    "the LED strip answers but the room controller at {} does not — relays, fan, \
                     dimmer and AC are unavailable until it is back",
                    self.esp.host()
                ),
            },
            (false, false) => PluginState::Degraded {
                reason: format!(
                    "neither the room controller at {} nor the LED strip is answering. Both are on \
                     the local network only, so this is expected away from home.",
                    self.esp.host()
                ),
            },
        }
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        let op = body.get("op").and_then(|v| v.as_str()).unwrap_or("").to_string();

        // ── why anything here is spawned at all ───────────────────────────────────────────────
        //
        // `Registry::deliver` awaits this **inside the session read loop** — deliberately, and the
        // reason is in `main.rs`: file-transfer chunks must be hashed in arrival order, so nothing is
        // spawned per packet. The consequence, which is not obvious from either end, is that anything
        // this function waits for stops the phone's *next* packet from being read off the socket at
        // all — every plugin's, not just this one's.
        //
        // That is what "the buttons are not quick to perform any action" was. Every relay command slept
        // `SETTLE_MS + stagger` = 1.9 s here before returning, so a second press 300 ms later was not
        // read for 1.9 s and then had to wait out the relay stagger on top: measured, two presses 300 ms
        // apart actuated 1.9 s apart, and a press on a *different* control was delayed just as long.
        //
        // So the split below is: **`apply` stays on this task, everything after it does not.**
        // Awaiting `apply` is what keeps two quick presses in the order the finger made them (it is what
        // hands the command to `Esp`'s single-consumer queue) and what lets a refusal be reported as a
        // failure for the op that failed. The settle is just a sleep before a read and has no business
        // holding the socket. The relay's own 1.5 s inrush stagger is untouched and is now the only thing
        // spacing two presses — which is the floor the hardware sets and not ours to remove.
        // The effect and palette lists, on request only. They are large and static compared with state, so
        // pushing them with every poll would be most of the traffic for none of the information.
        if op == "catalogue" {
            if let Some(peers) = &self.peers {
                let body = match Self::strip_catalogue(&self.wled).await {
                    Some(c) => serde_json::json!({ "op": "catalogue", "strip": c }),
                    None => serde_json::json!({
                        "op": "catalogue",
                        "strip": serde_json::Value::Null,
                        "reason": "the strip did not answer in time",
                    }),
                };
                peers
                    .broadcast(crate::protocol::Packet::Plugin { plugin: "lights".into(), body })
                    .await;
            }
            return;
        }
        if op == "get" {
            // A read, so there is no ordering to preserve and nothing to report — spawn it and let
            // `read_and_push` drop it if one is already running.
            tokio::spawn(Self::read_and_push(
                self.peers.clone(),
                self.esp.clone(),
                self.wled.clone(),
                self.light.clone(),
                self.ambient.clone(),
                self.reading.clone(),
            ));
            return;
        }
        match self.apply(&body).await {
            Ok(()) => {
                // How long to wait before reading back, and it is **not** one number for everything.
                //
                // The first version charged every command the ESP's relay stagger, which made turning the
                // LED strip on feel as slow as switching a mains relay even though the strip is a
                // different device on a different bus. And it read the stagger by calling
                // `esp.status()` — an extra HTTP round trip to the ESP on every single command, on the one
                // device in this system that must not be hammered.
                //
                // Resolved *before* spawning, because `stagger_ms` is the one part that needs `self` —
                // and it is a cached read, so it costs nothing here.
                let settle = match op.as_str() {
                    // Infrared. There is nothing to read back: the AC cannot report, and `/api/state`
                    // knows nothing about it. A settle here would be pure latency in exchange for
                    // re-reading two relays nobody touched.
                    "ac" => None,
                    // A different device, with no stagger of its own. Just long enough for the strip to
                    // apply the change before we ask it what it is.
                    "strip" => Some(STRIP_SETTLE_MS),
                    // A source change has to wait for the *engine*, not the device. `derive_source`
                    // reads "is a frame younger than 1.2 s", so a read-back at STRIP_SETTLE_MS would
                    // catch a starting engine before its first frame landed and report the source the
                    // user had just moved away from — the phone would show the tap being undone.
                    // 700 ms covers the ScreenCast settle (700 ms in `screencast::Session::open`) plus
                    // a frame; the phone's own 2 s poll corrects anything slower.
                    "source" => Some(SOURCE_SETTLE_MS),
                    // Nothing on either device changed, so there is nothing to read back — but the
                    // phone still needs the new value of `notify_flash` in the next state packet,
                    // and it is already in memory. No settle, immediate push.
                    "notify_flash" => Some(0),
                    // The mains side, which is what the stagger exists for.
                    _ => Some(SETTLE_MS + self.stagger_ms().await),
                };
                if let Some(ms) = settle {
                    // Not coalesced, unlike the polling read: this one is the confirmation of a command
                    // somebody just gave, and dropping it would leave the phone's optimistic value to
                    // expire on a timer instead of being answered.
                    let (peers, esp, wled) =
                        (self.peers.clone(), self.esp.clone(), self.wled.clone());
                    let (light, ambient) = (self.light.clone(), self.ambient.clone());
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                        Self::push_to(&peers, &esp, &wled, &light, &ambient).await;
                    });
                }
            }
            Err(e) => {
                tracing::info!(op = %op, "room command failed: {e}");
                if let Some(peers) = &self.peers {
                    peers
                        .broadcast(crate::protocol::Packet::Plugin {
                            plugin: "lights".into(),
                            // Sent as a failure the phone can show, not just logged here. A control that
                            // silently does nothing is the thing this whole plugin exists to stop.
                            body: serde_json::json!({ "op": "failed", "reason": e, "was": op }),
                        })
                        .await;
                }
            }
        }
    }

    async fn snapshot(&self) -> serde_json::Value {
        Self::read_room(&self.esp, &self.wled, &self.light, &self.ambient).await
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;

    /// The ids are wire values: the phone's Kotlin matches on them and they are written into
    /// `~/.config/orbit/lights.json`. Renaming one silently breaks the selector on a phone that has
    /// not been updated, and there is no error anywhere to notice it by.
    #[test]
    fn source_ids_and_order_are_the_contract() {
        let ids: Vec<&str> = SOURCES.iter().map(|(i, _)| *i).collect();
        assert_eq!(
            ids,
            ["off", "static", "music-perimeter", "music-edge", "music-spectrum", "screen"]
        );
        // Every label is human text, and every entry has one.
        for (id, label) in SOURCES {
            assert!(!label.is_empty(), "{id} has no label");
        }
    }

    /// Every mode must map to an id in the list and back, or a mode would exist that the phone can
    /// report but never select — which is exactly what happened before this file learned about
    /// screen mode.
    #[test]
    fn every_ambient_mode_is_selectable_and_round_trips() {
        for m in [Mode::Perimeter, Mode::EdgeVu, Mode::Screen] {
            let id = source_for_mode(m);
            assert!(SOURCES.iter().any(|(s, _)| *s == id), "{id} is not in the source list");
            assert_eq!(mode_for_source(id), Some(m));
        }
        // The two that do not run the engine must not claim a mode.
        assert_eq!(mode_for_source("off"), None);
        assert_eq!(mode_for_source("static"), None);
        assert_eq!(mode_for_source("nonsense"), None);
    }

    /// A running engine that is *landing frames* is the source. This is the easy half.
    #[test]
    fn a_live_engine_is_the_source_whatever_the_strip_says() {
        assert_eq!(derive_source(Some(Mode::EdgeVu), true, Some(true)), "music-edge");
        assert_eq!(derive_source(Some(Mode::Perimeter), true, Some(true)), "music-perimeter");
        assert_eq!(derive_source(Some(Mode::Screen), true, Some(true)), "screen");
        // Realtime frames go out over UDP, so a strip whose HTTP server is too busy to answer is
        // still being driven — reporting `unknown` here would be wrong in the one case the phone is
        // most likely to see, because streaming is *why* that server is busy.
        assert_eq!(derive_source(Some(Mode::Screen), false, None), "screen");
        // And a strip reporting itself off while frames land: the frames are the fact. WLED shows
        // realtime data regardless of its own power flag, and `on` is the stale value here.
        assert_eq!(derive_source(Some(Mode::EdgeVu), true, Some(false)), "music-edge");
    }

    /// The hard half, and the reason this is a function rather than a field.
    #[test]
    fn a_running_engine_that_is_not_landing_frames_is_not_the_source() {
        // `live` is None while the engine is running but has handed the strip back — 1.5 s of silence
        // on the audio path — or while every write is failing inside the 15 s grace. In both cases the
        // strip is showing its own effect, and saying "music" would be a lie the phone would render
        // as a highlighted row.
        assert_eq!(derive_source(None, true, Some(true)), "static");
        // Off is only ever the device's own power flag. Stopping the stream is *not* off: WLED holds
        // the last frame for HOLD_SECS and then resumes its own effect, so a stopped engine leaves a
        // lit strip.
        assert_eq!(derive_source(None, true, Some(false)), "off");
        // Answered but did not say whether it is on. It answered, so it is there and lit by whatever
        // it was doing; `static` is that, and it is the only honest choice that is not a guess about
        // power.
        assert_eq!(derive_source(None, true, None), "static");
        // Nothing answered and nothing is streaming: `off` and `static` differ only in a bit that was
        // not read, so neither may be claimed.
        assert_eq!(derive_source(None, false, None), "unknown");
    }

    /// `wanted` is the preference, and ambient.json is its authority whenever it says the lighting is
    /// on — so `orbitctl ambient off` cannot leave the phone showing a stale streaming source.
    #[test]
    fn wanted_follows_ambient_json_first_and_lights_json_only_for_the_rest() {
        assert_eq!(derive_wanted(true, Mode::EdgeVu, None), "music-edge");
        assert_eq!(derive_wanted(true, Mode::Screen, Some("off")), "screen");
        // Ambient off: now the stored bit decides, and only between the two it can express.
        assert_eq!(derive_wanted(false, Mode::Screen, Some("off")), "off");
        assert_eq!(derive_wanted(false, Mode::Screen, Some("static")), "static");
        // Never set. `static` rather than `off`, because claiming the user wants the strip powered
        // down on the strength of a missing field would darken a room on an upgrade.
        assert_eq!(derive_wanted(false, Mode::Perimeter, None), "static");
        // A streaming id left in lights.json while ambient.json says off — which is what
        // `orbitctl ambient off` produces, since it does not know about this file. The stale
        // streaming value must not win.
        assert_eq!(derive_wanted(false, Mode::EdgeVu, Some("music-edge")), "static");
    }

    /// `source` and `wanted` are allowed to disagree, and the disagreement is the useful part: it is
    /// how the phone shows "you asked for this and it is not happening".
    #[test]
    fn source_and_wanted_disagree_exactly_when_something_is_wrong() {
        // Asked for screen, engine running but no frames landing (strip unreachable).
        let wanted = derive_wanted(true, Mode::Screen, Some("screen"));
        let source = derive_source(None, false, None);
        assert_eq!(wanted, "screen");
        assert_eq!(source, "unknown");
        assert_ne!(wanted, source);
        // And the healthy case agrees.
        assert_eq!(derive_source(Some(Mode::Screen), true, Some(true)), "screen");
    }
}

#[cfg(test)]
mod strip_catalogue_tests {
    use super::named_slots;

    #[test]
    fn reserved_slots_are_dropped_without_renumbering_the_rest() {
        // The device's own shape: implemented names interleaved with `RSVD` placeholders that hold WLED's
        // numbering. If a filter reindexed, "Fireworks" here would come back as id 2 and the strip would
        // play something else entirely.
        let list = serde_json::json!(["Solid", "RSVD", "RSVD", "Fireworks", "RSVD", "Candle"]);
        let out = named_slots(Some(&list));
        assert_eq!(out.len(), 3);
        assert_eq!(out[0], serde_json::json!({ "id": 0, "name": "Solid" }));
        assert_eq!(out[1], serde_json::json!({ "id": 3, "name": "Fireworks" }));
        assert_eq!(out[2], serde_json::json!({ "id": 5, "name": "Candle" }));
    }

    #[test]
    fn an_empty_name_counts_as_reserved() {
        // Some builds pad with "" rather than "RSVD"; both mean "nothing here".
        let out = named_slots(Some(&serde_json::json!(["Solid", "", "Rainbow"])));
        assert_eq!(out.len(), 2);
        assert_eq!(out[1]["id"], 2);
    }

    #[test]
    fn a_missing_or_malformed_list_is_empty_rather_than_fatal() {
        assert!(named_slots(None).is_empty());
        assert!(named_slots(Some(&serde_json::json!({ "not": "a list" }))).is_empty());
        assert!(named_slots(Some(&serde_json::json!([]))).is_empty());
    }

    #[test]
    fn the_orbit_specific_effects_survive() {
        // These three are Orbit Node's own, at the end of the list, and are the reason the numbering has to
        // be preserved rather than compacted — they sit at high indices behind a long run of placeholders.
        let mut v: Vec<serde_json::Value> = (0..100).map(|_| serde_json::json!("RSVD")).collect();
        v.extend([
            serde_json::json!("Orbit Room Level"),
            serde_json::json!("Orbit Room Bands"),
            serde_json::json!("Orbit Sunrise"),
        ]);
        let out = named_slots(Some(&serde_json::Value::Array(v)));
        assert_eq!(out.len(), 3);
        assert_eq!(out[0]["id"], 100);
        assert_eq!(out[2]["name"], "Orbit Sunrise");
    }
}
