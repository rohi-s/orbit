//! The automation API — T16, PROJECT_PLAN §6.
//!
//! One vocabulary, two front doors: D-Bus (in `main.rs`) and local HTTP on **1799**. Both
//! land on the same methods here, so there is no second implementation to drift.
//!
//! ## Security, stated plainly because this drives mains hardware
//!
//! The ESP8266 has **no authentication at all** — `guard()` checks only the `Host` header.
//! So the daemon is the auth boundary, and this module is the boundary's outer wall. Three
//! things hold it up:
//!
//! **1. Loopback only.** `http::serve` refuses to bind anything else, loudly.
//!
//! **2. A token, because loopback is not enough.** This is the non-obvious one. Any page in
//! the user's browser can run
//! `fetch("http://127.0.0.1:1799/esp/relay?relay=1", {method:"POST"})`, and being on
//! loopback does not stop it — the browser is *already* on loopback. A required
//! `X-Orbit-Token` header defeats it twice: sending a custom header cross-origin forces a
//! CORS preflight, which this server never approves, and the value cannot be guessed anyway.
//! The token lives in `~/.local/state/orbit/api_token` at mode 0600.
//!
//! **3. State-changing routes require POST.** Not security on its own — a `<form>` or
//! `fetch` can POST — but it keeps a stray `<img src>` or a link preview from actuating
//! anything, and it makes the read-only routes obviously safe to poll.
//!
//! ## The browser extension is a client, and that did not relax any of the above
//!
//! `POST /browser/media` and `POST /browser/commands` exist for Orbit's WebExtension. The obvious
//! implementation — put the token in the extension so it can `fetch` this port — was **not** taken,
//! because it puts a credential equivalent to mains-relay control inside the browser, which is the one
//! process on this laptop that runs untrusted code all day.
//!
//! Instead the extension declares no host permission for `127.0.0.1` at all and cannot reach this
//! server. A native-messaging helper (`browser/host/orbit-browser-host.py`), spawned by the browser and
//! running with the user's own privileges, reads the token from `~/.local/state/orbit/api_token` and is
//! the only thing that talks to this port. It hardcodes the host, the port and those two paths, and it
//! rebuilds the payload from an allowlist rather than forwarding what the extension handed it. So the
//! extension holds exactly the authority "report media, collect media commands" — not "call the
//! automation API".
//!
//! Nothing in the server was loosened for it: no CORS header was added, no route became public, and
//! `/browser/*` needs the token like everything else. See `browser/README.md` §Security.
//!
//! ## What the API deliberately refuses to offer
//!
//! There is no `POST /esp/light?state=on`. The ESP exposes only a *toggle* and reports no
//! relay state, so an absolute setter would be a lie with a plausible name. Callers get
//! `POST /esp/relay?relay=1` — "flip relay 1" — which is exactly what the hardware does.
//! See `integration/esp.rs`.

pub mod barycentre;
pub mod deskprefs;
pub mod presets;
pub mod shortcuts;
pub mod profiles;
pub mod proximity;

use std::sync::Arc;

use crate::integration::esp::{Command, Esp};
use crate::integration::http::{self, Reply, Request};
use crate::integration::light::Light;
use crate::integration::hyperhdr::DEFAULT_PRIORITY;
use crate::plugin::Shared;

/// Chosen in the plan. Registered to nothing by IANA and clear of the usual dev-server
/// range, so it will not collide with something someone is debugging.
pub const HTTP_PORT: u16 = 1799;

pub struct Api {
    pub shared: Shared,
    /// Needed for the cost matrix, which is assembled by the registry rather than by any
    /// single plugin.
    pub plugins: Arc<crate::plugin::Registry>,
    pub light: Arc<Light>,
    pub esp: Arc<Esp>,
    pub profiles: Arc<profiles::Profiles>,
    pub proximity: Arc<proximity::Proximity>,
    /// Held so the HTTP surface can select and report the strip's source, which is the same control
    /// the phone has. A local automation ("watching a film: follow the screen") is exactly the kind of
    /// thing this API exists for, and it would otherwise be the one lighting control missing from it.
    pub ambient: Arc<crate::ambient::Ambient>,
    /// The voice engine and the wake listener, so Barycentre can carry a voice panel.
    ///
    /// Held here rather than reached through `Shared` because voice is not a plugin — it is driven by
    /// `main.rs` directly, for the same reason the ambient engine is.
    pub voice: Arc<crate::voice::VoiceEngine>,
    pub wake: Arc<crate::voice::wake::Wake>,
    token: String,
    /// Peers we have seen, keyed by device id — shared with the daemon rather than copied, so
    /// what this surface reports is what the link actually last heard.
    ///
    /// Held for one reason: the phone's own capability manifest arrives inside its `Identity` at
    /// handshake and was, until now, dropped on the floor by everything that could have used it.
    /// The D-Bus `peers()` returns four strings and throws the rest away. That manifest is what
    /// the phone's Settings screen is *made of*, so surfacing it here is what lets that screen
    /// move to the laptop.
    peers: std::sync::Arc<tokio::sync::RwLock<
        std::collections::HashMap<String, (crate::protocol::Identity, String)>>>,
}

/// Load or create the API token.
///
/// Regenerating it on every start would be more paranoid and much worse: any script or
/// Home Assistant automation holding the token would break on every daemon restart, and the
/// obvious workaround people reach for is disabling auth.
fn load_or_create_token() -> std::io::Result<String> {
    let dir = crate::protocol::state_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("api_token");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let t = existing.trim().to_string();
        if t.len() >= 32 {
            return Ok(t);
        }
    }
    let mut buf = [0u8; 24];
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    }
    let token: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(&path, &token)?;
    // 0600. The token is equivalent to relay control, so it must not be group- or
    // world-readable on a machine that might grow a second account.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(token)
}

/// The three things [`Api::gate`] can decide.
#[derive(Debug, PartialEq, Eq)]
enum Gate {
    /// A public read. Runs with no credential.
    Open,
    /// Everything else that could actuate. Needs `X-Orbit-Token`.
    NeedsToken,
    /// A private route asked for with GET.
    WrongMethod,
}

/// A PipeWire source name, made readable.
///
/// The names are accurate and unreadable — `alsa_input.pci-0000_00_1f.3.analog-stereo` is the built-in
/// jack. A picker full of those is a picker nobody uses, so the common shapes get a plain-English label
/// and anything unrecognised falls back to the name itself rather than to a guess.
fn friendly_mic(name: &str) -> String {
    if name.starts_with("bluez_input") {
        return "Bluetooth microphone".into();
    }
    if name.contains("usb") || name.contains("USB") {
        return "USB microphone".into();
    }
    if name.starts_with("alsa_input") {
        return "Built-in / 3.5 mm input".into();
    }
    name.to_string()
}


impl Api {
    pub fn new(
        shared: Shared,
        plugins: Arc<crate::plugin::Registry>,
        light: Arc<Light>,
        esp: Arc<Esp>,
        profiles: Arc<profiles::Profiles>,
        proximity: Arc<proximity::Proximity>,
        ambient: Arc<crate::ambient::Ambient>,
        voice: Arc<crate::voice::VoiceEngine>,
        wake: Arc<crate::voice::wake::Wake>,
        peers: std::sync::Arc<tokio::sync::RwLock<
            std::collections::HashMap<String, (crate::protocol::Identity, String)>>>,
    ) -> Arc<Self> {
        let token = load_or_create_token().unwrap_or_else(|e| {
            // Without a token the HTTP surface would be open to any local browser page, so
            // it is not started at all. D-Bus still works, and D-Bus is already
            // authenticated by the session bus.
            tracing::error!("could not establish an API token ({e}); HTTP API will refuse all requests");
            String::new()
        });
        Arc::new(Self {
            shared, plugins, light, esp, profiles, proximity, ambient, voice, wake, token, peers,
        })
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Paths whose **GET** anyone local may call without a token.
    ///
    /// This grants the read, not the path: a POST to anything here still needs the token. Several of
    /// these routes have a mutating twin at the same path, and the gate in [`Self::route`] is what
    /// keeps that twin private.
    ///
    /// Read-only routes anyone local may call without a token.
    ///
    /// Nothing here actuates, and all of it is already visible through `orbitctl`. Keeping
    /// status open makes the API usable from a shell one-liner while keeping every verb that
    /// touches hardware behind the token.
    fn is_public(path: &str) -> bool {
        matches!(
            path,
            // Reads only. The gate is an allowlist rather than a "POST needs a token" rule
            // on purpose: a new route is private until someone deliberately adds it here,
            // which is the safe direction to be wrong in.
            "/"
                | "/status"
                // A read of what the phone reported about itself at handshake. Nothing here is a
                // secret and nothing actuates — the grants are facts about the phone's own
                // settings, which the phone volunteered.
                | "/phone"
                | "/phone/shortcuts"
                | "/limitations"
                | "/light"
                | "/light/sources"
                | "/light/presets"
                | "/light/calibration"
                | "/light/keylight"
                | "/btaudio"
                | "/voice"
                | "/voice/history"
                | "/voice/mics"
                | "/desk/prefs"
                | "/desk/shortcuts"
                | "/esp"
                | "/esp/state"
                | "/esp/clock"
                | "/notifications/excluded"
                | "/notification/labels"
                | "/esp/alarms"
                | "/profiles"
                | "/lock"
                | "/cost"
                // The page itself. A GET that returns HTML and actuates nothing, so it belongs on the
                // read allowlist — and it *has* to be public, because a browser navigating to a URL
                // cannot be made to send an `X-Orbit-Token` header. The writes the page then makes do
                // carry the token; see `barycentre`'s module note for why embedding it is safe.
                | "/ui"
        )
    }

    /// Take the strip away from whatever is streaming to it, so an explicitly requested colour is
    /// actually visible.
    ///
    /// Screen-following and the music modes write every LED about twenty times a second over realtime
    /// UDP, and the last packet wins. A colour written underneath one survives about 50 ms: the call
    /// reports success, the wall does not change. Measured exactly that way.
    ///
    /// So asking for a specific colour is taken as asking for the thing painting over it to stop —
    /// which is a real side effect, and is therefore *reported* (`switched_from`) rather than done
    /// quietly. `Ok(None)` means nothing was streaming and nothing was changed.
    ///
    /// `is_running()` is asked of the engine rather than of `source_report()`. An earlier version read
    /// `source_report()["strip_source"]["source"]`; that key does not exist at that level, so the
    /// lookup silently returned nothing and the switch never fired.
    async fn take_strip_for_colour(&self) -> Result<Option<String>, String> {
        if !self.ambient.is_running() {
            return Ok(None);
        }
        let was = self.ambient.mode().as_str().to_string();
        crate::plugin::lights::LightsPlugin::apply_source(
            self.light.wled(),
            &Some(self.ambient.clone()),
            "static",
        )
        .await
        .map_err(|e| format!("could not take the strip: {e}"))?;
        Ok(Some(was))
    }

    /// What the gate decides about a request before any handler can see it.
    ///
    /// Pulled out as a pure function so it can be tested: constructing an `Api` needs every plugin and
    /// a live WLED, and the bug this replaced — a POST inheriting a GET's public exemption — was
    /// invisible in the code and obvious in one `curl`.
    fn gate(method: &str, path: &str) -> Gate {
        let mutating = !matches!(method, "GET" | "HEAD");
        let public = Self::is_public(path);
        if public && !mutating {
            Gate::Open
        } else if !public && !mutating {
            // A private route reached with GET. Reported as 405 rather than 401 because the method is
            // the thing that is wrong: sending a token would not help.
            Gate::WrongMethod
        } else {
            Gate::NeedsToken
        }
    }

    async fn route(self: Arc<Self>, req: Request) -> Reply {
        let post = req.method == "POST";
        let q = |k: &str| req.query.get(k).cloned().unwrap_or_default();
        let num = |k: &str| req.query.get(k).and_then(|v| v.parse::<i64>().ok());

        // Auth first, so a missing token can never reach a handler.
        //
        // The allowlist grants a **read**, not a path. Several routes are a public GET and a private
        // POST at the same path — `/desk/prefs`, `/notifications/excluded`, `/lock` — and an earlier
        // version of this gate asked only `is_public(path)`, so the POST inherited the GET's exemption
        // and actuated with no token at all. Measured: `POST /desk/prefs?key=show-battery&value=false`
        // returned `{"ok":true}` with no header, and the key really changed.
        //
        // So a mutating method never rides on a read exemption, whatever the path. See `Self::gate`.
        if let Gate::NeedsToken = Self::gate(&req.method, &req.path) {
            if self.token.is_empty() {
                return Reply::err(
                    503,
                    "no API token could be established at startup, so every mutating route \
                     is refused. See the journal. D-Bus is unaffected.",
                );
            }
            match &req.token {
                Some(t) if t == &self.token => {}
                Some(_) => return Reply::err(403, "X-Orbit-Token does not match"),
                None => {
                    return Reply::err(
                        401,
                        format!(
                            "this route needs the X-Orbit-Token header. The token is in \
                             {}/api_token — loopback alone is not protection, because the \
                             browser is on loopback too.",
                            crate::protocol::state_dir().display()
                        ),
                    )
                }
            }
        }
        // And method next, so a GET can never actuate.
        if let Gate::WrongMethod = Self::gate(&req.method, &req.path) {
            return Reply::err(
                405,
                format!("{} changes state and requires POST", req.path),
            );
        }

        match (req.method.as_str(), req.path.as_str()) {
            // ── discovery ───────────────────────────────────────────────────
            // ── the page ────────────────────────────────────────────────────
            (_, "/ui") => Reply::html(barycentre::page(&self.token)),

            (_, "/") => Reply::ok_json(
                serde_json::json!({
                    "service": "orbitd automation API",
                    "auth": "X-Orbit-Token header on every route except the public ones",
                    "page": "/ui",
                    "public_routes": ["/", "/ui", "/status", "/limitations", "/light", "/esp",
                                      "/profiles", "/lock", "/cost"],
                    "routes": {
                        "GET  /status": "daemon, peers, sessions",
                        "GET  /limitations": "everything not fully working, and why",
                        "GET  /light": "HyperHDR status and available effects",
                        "POST /light/color?r=&g=&b=&duration=": "duration in ms, optional",
                        "POST /light/effect?name=": "",
                        "POST /light/flash?r=&g=&b=&ms=": "notification blip; auto-clears",
                        "POST /light/clear": "hand back to the screen grabber",
                        "GET  /light/sources":
                            "what is driving the strip, what was asked for, and every source with a \
                             reason against anything that cannot run",
                        "POST /light/source?source=":
                            "off | static | music-perimeter | music-edge | screen",
                        "POST /light/notify-flash?on=":
                            "whether a notification may flash the strip",
                        "GET  /esp": "ESP status (read-only, safe to poll)",
                        "GET  /esp/alarms": "on-device schedules (read-only by design)",
                        "POST /esp/relay?relay=1-3": "FLIPS a relay; not an absolute set",
                        "POST /esp/fan?speed=0-4": "absolute",
                        "POST /esp/dim?mode=0-2": "absolute",
                        "POST /esp/ac?button=0-11": "infrared",
                        "POST /esp/wake": "wake-on-LAN to the laptop",
                        "POST /esp/action?id=0-26": "firmware runAction vocabulary",
                        "GET  /profiles": "",
                        "POST /profile?name=": "",
                        "POST /profiles/reload": "re-read profiles.json",
                        "GET  /notifications": "",
                        "POST /notification?key=&action=&value=": "dismiss|activate|action|reply",
                        "GET  /media": "",
                        "POST /media?action=&key=&value=": "play|pause|toggle|next|previous|stop|seek|volume",
                        "POST /browser/media": "the browser extension's per-tab media report; body is JSON",
                        "POST /browser/commands?after=&wait=": "long poll for queued per-tab commands",
                        "GET  /clipboard": "",
                        "POST /clipboard?text=": "or send the text as the request body",
                        "GET  /transfers": "",
                        "POST /send?path=": "offer a local file to the phone",
                        "GET  /lock": "proximity-lock status",
                        "POST /lock?on=true|false&grace=secs": "",
                        "GET  /cost": "the performance matrix",
                    },
                    "not_offered": {
                        "POST /esp/light?state=on":
                            "the ESP exposes only a toggle and reports no relay state, so an \
                             absolute setter would be a lie with a plausible name. Use \
                             /esp/relay.",
                    },
                })
                .to_string(),
            ),

            // The phone as the laptop can see it: what it is, and what Orbit is allowed to do
            // on it. Everything here is the phone's own report from handshake — this surface
            // invents nothing and cannot itself change a grant, which is the honest shape of the
            // thing: Android will not let a laptop grant a permission, so the page shows state and
            // points at the screen, and the last tap stays on the phone.
            // Which Orbit actions the phone publishes as Android shortcuts — which is what makes
            // them selectable inside a Samsung routine. The catalogue comes from the phone (only the
            // installed app knows what its own build can do); this side stores and sends the choice.
            (_, "/phone/shortcuts") if !post => {
                Reply::ok_json(self.shared.shortcuts.snapshot_value().to_string())
            }

            ("POST", "/phone/shortcuts") => {
                // Comma-separated, in order — the order is the only control over how they appear in
                // the Routines picker, so it is preserved rather than sorted.
                let ids: Vec<String> = q("ids")
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
                match self.shared.shortcuts.publish(ids).await {
                    Ok(()) => Reply::ok_json(serde_json::json!({"ok": true}).to_string()),
                    Err(e) => Reply::err(503, e),
                }
            }

            (_, "/phone") => {
                let peers = self.peers.read().await;
                let phone = peers.values().find(|(id, _fp)| {
                    matches!(id.device_type, crate::protocol::DeviceType::Phone)
                });
                match phone {
                    // The TLS fingerprint is deliberately left out: this route is readable
                    // without a token, and a settings screen has no use for it.
                    Some((id, _fp)) => Reply::ok_json(
                        serde_json::json!({
                            "seen": true,
                            "device_id": id.device_id,
                            "device_name": id.device_name,
                            "plugins": id.plugins,
                            // Verbatim, not reshaped. The phone owns this schema (see the note on
                            // `Identity::capabilities`) and a translation layer here would be one
                            // more thing to keep in lockstep for no gain.
                            "capabilities": id.capabilities,
                        })
                        .to_string(),
                    ),
                    // Not an error: a phone that has never connected is a normal state on a fresh
                    // install, and the page should say so rather than show an empty grant list that
                    // reads as "everything is denied".
                    None => Reply::ok_json(
                        serde_json::json!({ "seen": false }).to_string(),
                    ),
                }
            }

            (_, "/status") => {
                let sessions: Vec<String> = self
                    .shared
                    .notification
                    .list()
                    .iter()
                    .map(|n| n.device_id.clone())
                    .collect();
                Reply::ok_json(
                    serde_json::json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "profile_active": self.profiles.active(),
                        "notifications": self.shared.notification.list().len(),
                        "media_sessions": self.shared.media.list().len(),
                        "transfers_active": self.shared.filetransfer.live().len(),
                        "clipboard_entries": self.shared.clipboard.history().len(),
                        "notification_devices": sessions,
                    })
                    .to_string(),
                )
            }

            (_, "/limitations") => {
                let mut all = self.esp.limitations().await;
                let s = self.light.status().await;
                if !s.reachable {
                    all.push(format!(
                        "ambient lighting: {}",
                        s.reason.unwrap_or_else(|| "HyperHDR unreachable".into())
                    ));
                }
                // Named rather than silent, because the symptom on the phone — a media card with a
                // title and no progress bar — looks like a bug in the phone.
                if !self
                    .shared
                    .deskmedia
                    .browser_status()
                    .get("connected")
                    .and_then(|c| c.as_bool())
                    .unwrap_or(false)
                {
                    all.push(
                        "browser media: the Orbit browser extension is not reporting, so tabs fall \
                         back to MPRIS. On Firefox that means no duration, no artwork, a playhead at \
                         zero, one player for the whole browser instead of one per tab, and no \
                         per-tab volume. Install it — see browser/README.md."
                            .to_string(),
                    );
                }
                Reply::ok_json(serde_json::json!({"limitations": all}).to_string())
            }

            // ── lights ──────────────────────────────────────────────────────
            (_, "/light") => Reply::ok_json(
                serde_json::to_string(&self.light.status().await).unwrap_or_default(),
            ),

            ("POST", "/light/color") => {
                let (r, g, b) = (num("r"), num("g"), num("b"));
                match (r, g, b) {
                    (Some(r), Some(g), Some(b))
                        if (0..=255).contains(&r) && (0..=255).contains(&g) && (0..=255).contains(&b) =>
                    {
                        let rgb = [r as u8, g as u8, b as u8];
                        let dur = num("duration").and_then(|d| u32::try_from(d).ok());
                        // A timed colour is a *flash* — it puts itself back — so it must not evict a
                        // stream it is only borrowing the strip from. An untimed one is a request for
                        // the strip to be this colour and stay this colour, so it takes it.
                        let switched_from = if dur.is_none() {
                            match self.take_strip_for_colour().await {
                                Ok(v) => v,
                                Err(e) => return Reply::err(503, e),
                            }
                        } else {
                            None
                        };
                        match self.light.set_color(rgb, DEFAULT_PRIORITY, dur).await {
                            Ok(()) => Reply::ok_json(
                                serde_json::json!({
                                    "ok": true, "rgb": rgb, "switched_from": switched_from
                                })
                                .to_string(),
                            ),
                            Err(e) => Reply::err(503, e),
                        }
                    }
                    _ => Reply::err(400, "need r, g and b as integers 0-255"),
                }
            }

            ("POST", "/light/effect") => {
                let name = q("name");
                if name.is_empty() {
                    return Reply::err(400, "need ?name=; GET /light lists available effects");
                }
                match self.light.set_effect(&name, DEFAULT_PRIORITY).await {
                    Ok(()) => Reply::ok_json(serde_json::json!({"ok": true}).to_string()),
                    Err(e) => Reply::err(503, e),
                }
            }

            ("POST", "/light/flash") => {
                let rgb = [
                    num("r").unwrap_or(0).clamp(0, 255) as u8,
                    num("g").unwrap_or(120).clamp(0, 255) as u8,
                    num("b").unwrap_or(255).clamp(0, 255) as u8,
                ];
                let ms = num("ms").unwrap_or(1200).clamp(50, 30_000) as u32;
                match self.light.flash(rgb, ms).await {
                    // `flashed: false` rather than an error: the preference being off is a normal
                    // answer, and a 503 would make a caller retry something that is working as asked.
                    Ok(true) => Reply::ok_json(serde_json::json!({"ok": true, "flashed": true}).to_string()),
                    Ok(false) => Reply::ok_json(serde_json::json!({
                        "ok": true,
                        "flashed": false,
                        "reason": "notification flashes are switched off — the phone's Lights screen \
                                   has the toggle, or POST /light/notify-flash?on=true",
                    }).to_string()),
                    Err(e) => Reply::err(503, e),
                }
            }

            // What drives the strip. GET reports, POST selects — the same contract the phone's
            // `{"op":"source"}` uses, over the same code, so the two surfaces cannot disagree.
            (_, "/light/sources") => Reply::ok_json(
                crate::plugin::lights::LightsPlugin::source_report(
                    self.light.wled(),
                    &Some(self.light.clone()),
                    &Some(self.ambient.clone()),
                )
                .await
                .to_string(),
            ),

            ("POST", "/light/source") => {
                let id = q("source");
                if id.is_empty() {
                    return Reply::err(400, "need ?source=; GET /light/sources lists them");
                }
                match crate::plugin::lights::LightsPlugin::apply_source(
                    self.light.wled(),
                    &Some(self.ambient.clone()),
                    &id,
                )
                .await
                {
                    Ok(()) => Reply::ok_json(serde_json::json!({"ok": true, "wanted": id}).to_string()),
                    Err(e) => Reply::err(503, e),
                }
            }

            ("POST", "/light/notify-flash") => {
                let on = match q("on").as_str() {
                    "true" | "1" | "on" => true,
                    "false" | "0" | "off" => false,
                    _ => return Reply::err(400, "need ?on=true or ?on=false"),
                };
                self.light.set_notify_flash(on);
                crate::plugin::lights::remember_notify_flash(on);
                Reply::ok_json(serde_json::json!({"ok": true, "notify_flash": on}).to_string())
            }

            // Brightness had no HTTP route at all — it was reachable from the phone over the session
            // protocol and, since 2026-08-27, over D-Bus, but not from here. Deliberately does not touch
            // `on`: turning the strip up without first thinking about whether it is on is how someone
            // actually uses this, which is the same reasoning the phone's path records.
            ("POST", "/light/brightness") => {
                let bri = match num("bri") {
                    Some(v) if (0..=255).contains(&v) => v as u8,
                    _ => return Reply::err(400, "need ?bri=0-255"),
                };
                match self
                    .light
                    .wled()
                    .json_post("/json/state", serde_json::json!({ "bri": bri }))
                    .await
                {
                    Ok(()) => Reply::ok_json(
                        serde_json::json!({"ok": true, "brightness": bri}).to_string(),
                    ),
                    Err(e) => Reply::err(503, e),
                }
            }

            ("POST", "/light/clear") => match self.light.clear_all_ours().await {
                Ok(()) => Reply::ok_json(serde_json::json!({"ok": true}).to_string()),
                Err(e) => Reply::err(503, e),
            },

            // ── ESP ─────────────────────────────────────────────────────────
            // The device's own clock, and whether it is set. Its own route rather than a field on
            // `/esp`, because a schedule page has to be able to say "this device does not know the time"
            // — alarms are frozen until NTP locks, so a list of schedules that look armed is a lie until
            // `sync` is 1. See `BACKLOG.md` §0c.
            (_, "/esp/clock") => {
                let st = self.esp.status().await;
                let raw = st.raw.clone().unwrap_or(serde_json::Value::Null);
                Reply::ok_json(
                    serde_json::json!({
                        "reachable": st.reachable,
                        "synced": raw.get("sync").and_then(|v| v.as_i64()).map(|v| v == 1),
                        "time": raw.get("t").and_then(|v| v.as_str()),
                        "minute_of_day": raw.get("min").and_then(|v| v.as_i64()),
                        "day_of_week": raw.get("dow").and_then(|v| v.as_i64()),
                    })
                    .to_string(),
                )
            }

            (_, "/esp") => Reply::ok_json(
                serde_json::to_string(&self.esp.status().await).unwrap_or_default(),
            ),

            // Relay/fan/dimmer state, when the firmware serves it. 501 rather than 404 on
            // absence: the route exists and is correct, the *device* cannot answer it yet,
            // and those are different things for a client deciding whether to retry.
            (_, "/esp/state") => match self.esp.state().await {
                Some(st) => Reply::ok_json(
                    serde_json::to_string(&st).unwrap_or_else(|e| e.to_string()),
                ),
                None => Reply::json(501, serde_json::json!({
                    "error": "this ESP does not report relay state yet. Absolute control still \
                              works — POST /esp/relay/set compares against the optocouplers on \
                              the device itself. What is missing is only being able to *read* \
                              the current state: one wire (Arduino D1 -> level shifter -> \
                              NodeMCU D1) plus the Arduino v1.5 flash.",
                    "available": false,
                    "absolute_control_works": "POST /esp/relay/set?relay=N&on=true",
                }).to_string()),
            },

            (_, "/esp/alarms") => match self.esp.alarms().await {
                Ok(a) => Reply::ok_json(a.to_string()),
                Err(e) => Reply::err(503, e),
            },

            // Absolute set, distinct from the toggle on purpose. Fails with a stated reason
            // when the device cannot report state, rather than quietly degrading into a
            // toggle — a caller that asked for "on" and got "flipped" has been lied to.
            // ── strip presets ───────────────────────────────────────────────
            // ── Strip calibration ───────────────────────────────────────────────
            //
            // An LED strip is not a calibrated display: its red is usually too strong and its white has a
            // cast, and no amount of sending better numbers fixes that — only sending corrected ones.
            // See `integration/calibration.rs` for the stage order and for what is deliberately absent.
            // ── The laptop as the phone's audio device ──────────────────────────
            //
            // The one of §0b's three tangled features that actually works. See
            // `integration/btaudio.rs` for why this is *not* the route-switching control the user had
            // removed, and for how the phone is told apart from the paired headsets.
            // ── Voice ───────────────────────────────────────────────────────────
            (_, "/voice") if !post => {
                let sp = self.voice.speaker().config().await;
                let wk = self.wake.status().await;
                Reply::ok_json(
                    serde_json::json!({
                        "speak": sp,
                        "wake": wk,
                        "commands": crate::voice::intent::INTENTS
                            .iter()
                            .map(|i| serde_json::json!({
                                "name": i.name, "description": i.description,
                            }))
                            .collect::<Vec<_>>(),
                    })
                    .to_string(),
                )
            }

            ("POST", "/voice/speak") => {
                let mut c = self.voice.speaker().config().await;
                let flag = |key: &str, cur: bool| -> Result<bool, String> {
                    match req.query.get(key) {
                        None => Ok(cur),
                        Some(v) => match v.as_str() {
                            "1" | "true" | "on" | "yes" => Ok(true),
                            "0" | "false" | "off" | "no" => Ok(false),
                            other => Err(format!("{key} takes true or false, not {other:?}")),
                        },
                    }
                };
                match (|| -> Result<(), String> {
                    c.enabled = flag("enabled", c.enabled)?;
                    c.duck = flag("duck", c.duck)?;
                    c.speakers = flag("speakers", c.speakers)?;
                    Ok(())
                })() {
                    Err(e) => return Reply::err(400, e),
                    Ok(()) => {}
                }
                // Kept in step with the in-memory flag `say` consults, or the switch would appear to
                // work and change nothing until a restart.
                self.voice.set_speak(c.enabled);
                match self.voice.speaker().set_config(c.clone()).await {
                    Ok(()) => Reply::ok_json(serde_json::json!({"ok": true, "speak": c}).to_string()),
                    Err(e) => Reply::err(503, e),
                }
            }

            ("POST", "/voice/wake") => {
                let mut c = self.wake.config().await;
                if let Some(v) = req.query.get("enabled") {
                    c.enabled = matches!(v.as_str(), "1" | "true" | "on" | "yes");
                }
                if let Some(v) = req.query.get("words") {
                    c.words = v
                        .split(',')
                        .map(|w| w.trim().to_string())
                        .filter(|w| !w.is_empty())
                        .collect();
                }
                for (key, field) in [("threshold", &mut c.threshold), ("vad", &mut c.vad)] {
                    if let Some(v) = req.query.get(key) {
                        match v.parse::<f32>() {
                            Ok(n) if (0.0..=1.0).contains(&n) => *field = n,
                            _ => return Reply::err(400, format!("{key} must be between 0 and 1")),
                        }
                    }
                }
                match self.wake.set_config(c).await {
                    Ok(()) => Reply::ok_json(
                        serde_json::to_string(&self.wake.status().await).unwrap_or_default(),
                    ),
                    Err(e) => Reply::err(400, e),
                }
            }

            // The microphones this laptop could listen on, for the Barycentre picker.
            //
            // Monitors are excluded: `…analog-stereo.monitor` is the *output* being played, so choosing
            // it would make the assistant listen to itself — which it would then hear as speech.
            (_, "/voice/mics") if !post => {
                let out = tokio::process::Command::new("pactl")
                    .args(["list", "sources", "short"])
                    .output()
                    .await;
                let mut mics = vec![serde_json::json!({
                    "id": "node",
                    "label": "Orbit Node (the room microphone)",
                })];
                if let Ok(o) = out {
                    for line in String::from_utf8_lossy(&o.stdout).lines() {
                        let name = line.split('\t').nth(1).unwrap_or("");
                        if name.is_empty() || name.ends_with(".monitor") {
                            continue;
                        }
                        mics.push(serde_json::json!({
                            "id": name,
                            "label": friendly_mic(name),
                        }));
                    }
                }
                mics.push(serde_json::json!({
                    "id": "laptop",
                    "label": "This laptop's default input",
                }));
                Reply::ok_json(
                    serde_json::json!({
                        "mics": mics,
                        "using": self.wake.config().await.source,
                        "note": "a USB microphone is worth more than the 3.5 mm jack here — the \
                                 analogue input shares a ground with the chassis and picks up the \
                                 noise the machine itself makes",
                    })
                    .to_string(),
                )
            }

            ("POST", "/voice/mic") => {
                let id = q("id");
                if id.is_empty() {
                    return Reply::err(400, "need ?id=; GET /voice/mics lists them");
                }
                let mut c = self.wake.config().await;
                c.source = id.clone();
                match self.wake.set_config(c).await {
                    // The listener notices within a cycle and restarts on the new source; it does not
                    // need telling.
                    Ok(()) => Reply::ok_json(serde_json::json!({"ok": true, "using": id}).to_string()),
                    Err(e) => Reply::err(400, e),
                }
            }

            ("POST", "/voice/mute") => {
                let on = matches!(q("muted").as_str(), "1" | "true" | "on" | "yes");
                self.wake.set_muted(on);
                Reply::ok_json(
                    serde_json::to_string(&self.wake.status().await).unwrap_or_default(),
                )
            }

            // Newest first, because that is the end anybody reads.
            (_, "/voice/history") if !post => {
                let mut all = crate::voice::history::load();
                all.reverse();
                Reply::ok_json(serde_json::json!({"history": all}).to_string())
            }

            ("POST", "/voice/history/clear") => match crate::voice::history::clear() {
                Ok(()) => Reply::ok_json(serde_json::json!({"ok": true}).to_string()),
                Err(e) => Reply::err(503, e),
            },

            (_, "/btaudio") if !post => {
                Reply::ok_json(serde_json::to_string(&crate::integration::btaudio::status().await)
                    .unwrap_or_default())
            }

            ("POST", "/btaudio/connect") => {
                match crate::integration::btaudio::connect().await {
                    Ok(msg) => Reply::ok_json(
                        serde_json::json!({"ok": true, "message": msg}).to_string(),
                    ),
                    // 503, not 400: nothing is wrong with the request — the phone is out of range, or
                    // its Bluetooth is off, or nothing is paired. All conditions of the world.
                    Err(e) => Reply::err(503, e),
                }
            }

            ("POST", "/btaudio/disconnect") => {
                match crate::integration::btaudio::disconnect().await {
                    Ok(msg) => Reply::ok_json(
                        serde_json::json!({"ok": true, "message": msg}).to_string(),
                    ),
                    Err(e) => Reply::err(503, e),
                }
            }

            (_, "/light/calibration") if !post => {
                let c = self.light.wled().calibration();
                Reply::ok_json(
                    serde_json::json!({
                        "calibration": c,
                        "identity": c.is_identity() && !c.anti_flicker,
                        "temperatures": ["disabled", "cold", "neutral", "warm", "custom"],
                        "note": "applies to everything this laptop streams — static colour, both music \
                                 modes and screen following. On-device effects run on the ESP and are \
                                 not affected.",
                    })
                    .to_string(),
                )
            }

            ("POST", "/light/calibration") => {
                // Start from what is stored and change only what was named, so a caller adjusting one
                // knob does not silently reset the other eight to their defaults.
                let mut c = self.light.wled().calibration();
                let chan = |key: &str, cur: [u8; 3]| -> Result<[u8; 3], String> {
                    let mut out = cur;
                    for (i, ax) in ["r", "g", "b"].iter().enumerate() {
                        let name = format!("{key}_{ax}");
                        if let Some(v) = req.query.get(&name) {
                            let n: i64 = v
                                .parse()
                                .map_err(|_| format!("{name} must be a whole number 0-255"))?;
                            if !(0..=255).contains(&n) {
                                return Err(format!("{name} must be 0-255, got {n}"));
                            }
                            out[i] = n as u8;
                        }
                    }
                    Ok(out)
                };
                let gain = |key: &str, cur: f32| -> Result<f32, String> {
                    match req.query.get(key) {
                        None => Ok(cur),
                        Some(v) => {
                            let n: f32 = v.parse().map_err(|_| format!("{key} must be a number"))?;
                            if !n.is_finite() || !(0.0..=4.0).contains(&n) {
                                return Err(format!("{key} must be between 0 and 4, got {v}"));
                            }
                            Ok(n)
                        }
                    }
                };

                match (|| -> Result<(), String> {
                    c.white = chan("white", c.white)?;
                    c.black = chan("black", c.black)?;
                    c.temperature_rgb = chan("temp", c.temperature_rgb)?;
                    c.saturation_gain = gain("saturation", c.saturation_gain)?;
                    c.luminance_gain = gain("luminance", c.luminance_gain)?;
                    if let Some(t) = req.query.get("temperature") {
                        if t != "custom"
                            && crate::integration::calibration::temperature_preset(t).is_none()
                        {
                            return Err(format!(
                                "temperature must be one of disabled, cold, neutral, warm, custom — \
                                 got {t:?}"
                            ));
                        }
                        c.temperature = t.clone();
                    }
                    if let Some(v) = req.query.get("floor") {
                        let n: f32 = v.parse().map_err(|_| "floor must be a number".to_string())?;
                        if !n.is_finite() || !(0.0..=1.0).contains(&n) {
                            return Err(format!("floor must be between 0 and 1, got {v}"));
                        }
                        c.backlight_threshold = n;
                    }
                    for (key, field) in [
                        ("floor_colored", &mut c.backlight_colored),
                        ("anti_flicker", &mut c.anti_flicker),
                    ] {
                        if let Some(v) = req.query.get(key) {
                            *field = match v.as_str() {
                                "1" | "true" | "on" | "yes" => true,
                                "0" | "false" | "off" | "no" => false,
                                other => {
                                    return Err(format!("{key} takes true or false, not {other:?}"))
                                }
                            };
                        }
                    }
                    Ok(())
                })() {
                    Err(e) => return Reply::err(400, e),
                    Ok(()) => {}
                }

                match self.light.wled().set_calibration(c.clone()) {
                    Ok(()) => Reply::ok_json(
                        serde_json::json!({"ok": true, "calibration": c}).to_string(),
                    ),
                    Err(e) => Reply::err(503, e),
                }
            }

            // ── the keyboard light (#63) ────────────────────────────────────
            //
            // Two routes rather than one because the read is public and the write is not, which is the
            // same split `/light/calibration` has and for the same reason: anyone local may see how the
            // desk is lit, only a token holder may light it.
            (_, "/light/keylight") if !post => {
                let k = self.light.wled().keylight();
                let leds = crate::integration::wled::bottom_edge(
                    crate::integration::wled::LAYOUT_LEDS,
                );
                Reply::ok_json(
                    serde_json::json!({
                        "keylight": {
                            "on": k.on, "brightness": k.brightness, "warmth": k.warmth,
                        },
                        "rgb": k.rgb(),
                        "leds": leds.len(),
                        "min_master_brightness": crate::integration::keylight::MIN_MASTER_BRIGHTNESS,
                        "note": "the bottom edge of the strip — the 32 LEDs nearest the desk — is held \
                                 at this colour as a floor, whatever is driving the strip. It only ever \
                                 raises a pixel, so a bright picture keeps its own bottom edge. With \
                                 nothing else streaming the daemon keeps the strip itself, so the \
                                 node's own effect will not run while this is on.",
                    })
                    .to_string(),
                )
            }

            ("POST", "/light/keylight") => {
                // Start from what is stored and change only what was named — see the note on
                // `/light/calibration` above, which this deliberately mirrors.
                let mut k = self.light.wled().keylight();
                // Whether this request *asked* for the light, not whether it changed the stored value.
                // See the same decision in `light_keylight`: an absolute "on" has to be able to fix a
                // strip that was switched off since, or the switch does nothing in the one situation it
                // is for.
                let mut asked_on = false;
                match (|| -> Result<(), String> {
                    if let Some(v) = req.query.get("on") {
                        k.on = match v.as_str() {
                            "1" | "true" | "on" | "yes" => true,
                            "0" | "false" | "off" | "no" => false,
                            other => return Err(format!("on takes true or false, not {other:?}")),
                        };
                        asked_on = k.on;
                    }
                    if let Some(v) = req.query.get("brightness") {
                        let n: i64 =
                            v.parse().map_err(|_| "brightness must be a whole number".to_string())?;
                        if !(0..=255).contains(&n) {
                            return Err(format!("brightness must be 0-255, got {v}"));
                        }
                        k.brightness = n as u8;
                    }
                    if let Some(v) = req.query.get("warmth") {
                        let n: f32 = v.parse().map_err(|_| "warmth must be a number".to_string())?;
                        if !n.is_finite() || !(0.0..=1.0).contains(&n) {
                            return Err(format!("warmth must be between 0 and 1, got {v}"));
                        }
                        k.warmth = n;
                    }
                    Ok(())
                })() {
                    Err(e) => return Reply::err(400, e),
                    Ok(()) => {}
                }
                if let Err(e) = self.light.wled().set_keylight(k.clone()) {
                    return Reply::err(503, e);
                }
                // Only when the light was asked for. See the same decision in `light_keylight`.
                let note = if asked_on {
                    crate::integration::keylight::ensure_visible(
                        self.light.wled(),
                        self.ambient.is_running(),
                    )
                    .await
                } else {
                    None
                };
                Reply::ok_json(
                    serde_json::json!({
                        "ok": true,
                        "keylight": {
                            "on": k.on, "brightness": k.brightness, "warmth": k.warmth,
                        },
                        "rgb": k.rgb(),
                        "note": note,
                    })
                    .to_string(),
                )
            }

            ("POST", "/light/calibration/reset") => {
                let d = crate::integration::calibration::Calibration::default();
                match self.light.wled().set_calibration(d.clone()) {
                    Ok(()) => Reply::ok_json(
                        serde_json::json!({"ok": true, "calibration": d}).to_string(),
                    ),
                    Err(e) => Reply::err(503, e),
                }
            }

            (_, "/light/presets") if !post => Reply::ok_json(
                serde_json::json!({"presets": presets::load()}).to_string(),
            ),

            ("POST", "/light/presets/save") => {
                // Colour and brightness are optional *individually*: a preset is a partial state, so
                // "just this colour" and "just this brightness" are both legitimate things to save. See
                // the module note.
                let rgb = (num("r"), num("g"), num("b"));
                let preset = presets::Preset {
                    name: q("name"),
                    r: rgb.0.map(|v| v.clamp(0, 255) as u8),
                    g: rgb.1.map(|v| v.clamp(0, 255) as u8),
                    b: rgb.2.map(|v| v.clamp(0, 255) as u8),
                    brightness: num("bri").map(|v| v.clamp(0, 255) as u8),
                };
                match presets::save(preset) {
                    Ok(list) => Reply::ok_json(
                        serde_json::json!({"ok": true, "presets": list}).to_string(),
                    ),
                    Err(e) => Reply::err(400, e),
                }
            }

            ("POST", "/light/presets/delete") => match presets::delete(&q("name")) {
                Ok(list) => {
                    Reply::ok_json(serde_json::json!({"ok": true, "presets": list}).to_string())
                }
                Err(e) => Reply::err(404, e),
            },

            ("POST", "/light/presets/apply") => {
                let name = q("name");
                let Some(p) = presets::find(&name) else {
                    return Reply::err(404, format!("no preset called {name:?}"));
                };
                // ── A colour cannot win against a stream ────────────────────────
                //
                // If screen-following or a music mode is live, it writes every LED twenty times a second
                // over realtime UDP, and the last packet wins. So a preset applied underneath one is
                // overwritten within 50 ms: every call reports success and the wall does not change.
                // Measured exactly that way — the brightness stuck and the colour vanished.
                //
                // So a preset that carries a colour takes the strip first. That is a real side effect and
                // it is the honest one: asking for a specific colour *is* asking for the thing currently
                // painting over it to stop. Reported back in `switched_from` rather than done silently.
                let mut switched_from: Option<String> = None;
                if p.r.is_some() {
                    match self.take_strip_for_colour().await {
                        Ok(v) => switched_from = v,
                        Err(e) => return Reply::err(503, e),
                    }
                }

                // Brightness first, then colour. The other order shows the previous brightness for one
                // frame at the new colour, which on a 99-LED strip is a visible flash.
                let mut done = Vec::new();
                if let Some(bri) = p.brightness {
                    match self
                        .light
                        .wled()
                        .json_post("/json/state", serde_json::json!({ "bri": bri }))
                        .await
                    {
                        Ok(()) => done.push("brightness"),
                        Err(e) => return Reply::err(503, e),
                    }
                }
                if let (Some(r), Some(g), Some(b)) = (p.r, p.g, p.b) {
                    match self.light.set_color([r, g, b], DEFAULT_PRIORITY, None).await {
                        Ok(()) => done.push("colour"),
                        Err(e) => return Reply::err(503, e.to_string()),
                    }
                }
                if done.is_empty() {
                    return Reply::err(
                        400,
                        format!("{name:?} holds nothing to apply — it has neither a colour nor a brightness"),
                    );
                }
                Reply::ok_json(
                    serde_json::json!({
                        "ok": true,
                        "applied": done,
                        "name": p.name,
                        "switched_from": switched_from,
                    })
                    .to_string(),
                )
            }

            // ── which apps may reach the desktop ────────────────────────────
            //
            // The list the user asked for a settings page for: *"we can have a settign page to select
            // app to exclude or incluide."* Paired with `/notification/labels`, which is what makes it
            // usable — you exclude apps you have actually seen, rather than typing package names.
            // ── The extension's own preferences ─────────────────────────────────
            //
            // Read is public because the page needs it on every refresh and the values are display
            // toggles, not secrets. Writing goes through the token like everything else.
            (_, "/desk/prefs") if !post => {
                match deskprefs::all() {
                    Ok(rows) => Reply::ok_json(
                        serde_json::json!({
                            "prefs": rows
                                .iter()
                                .map(|(k, v)| serde_json::json!({
                                    "key": k.name,
                                    "label": k.label,
                                    "help": k.help,
                                    "kind": match k.kind {
                                        deskprefs::Kind::Bool => "bool",
                                        deskprefs::Kind::Int(..) => "int",
                                    },
                                    "min": match k.kind {
                                        deskprefs::Kind::Int(lo, _) => Some(lo),
                                        _ => None,
                                    },
                                    "max": match k.kind {
                                        deskprefs::Kind::Int(_, hi) => Some(hi),
                                        _ => None,
                                    },
                                    "value": v,
                                }))
                                .collect::<Vec<_>>(),
                            // Said once, here, because it is the one surprising thing about this
                            // section: these apply immediately, unlike changed extension JS.
                            "note": "these take effect in the popup at once — no logout needed",
                        })
                        .to_string(),
                    ),
                    Err(e) => Reply::err(503, e),
                }
            }

            ("POST", "/desk/prefs") => {
                let (k, v) = (q("key"), q("value"));
                if k.is_empty() {
                    return Reply::err(400, "need ?key= and ?value=; GET /desk/prefs lists both");
                }
                match deskprefs::set(&k, &v) {
                    Ok(now) => Reply::ok_json(
                        serde_json::json!({"ok": true, "key": k, "value": now}).to_string(),
                    ),
                    // A rejected key or an unparseable value is the caller's fault (400); a missing
                    // schema or a failing `gsettings` is this machine's (503).
                    Err(e) if e.contains("not a settable key") || e.contains("takes") || e.contains("between") => {
                        Reply::err(400, e)
                    }
                    Err(e) => Reply::err(503, e),
                }
            }

            // ── Keyboard shortcuts, in GNOME's own list ─────────────────────────
            //
            // See `shortcuts.rs` for why this populates GNOME's custom-keybindings rather than
            // grabbing keys in the Shell, and for the rules that keep somebody else's three existing
            // shortcuts from being destroyed by a careless rewrite of a shared list.
            (_, "/desk/shortcuts") if !post => {
                let bound = shortcuts::all();
                Reply::ok_json(
                    serde_json::json!({
                        "actions": shortcuts::ACTIONS
                            .iter()
                            .map(|a| serde_json::json!({"id": a.id, "label": a.label}))
                            .collect::<Vec<_>>(),
                        "shortcuts": match &bound {
                            Ok(v) => v
                                .iter()
                                .map(|s| serde_json::json!({
                                    "path": s.path,
                                    "action": s.action,
                                    "label": s.label,
                                    "binding": s.binding,
                                }))
                                .collect::<Vec<_>>(),
                            Err(_) => Vec::new(),
                        },
                        "error": bound.err(),
                        // Said here because it is the one non-obvious property of this feature, and
                        // the reason it was built this way round.
                        "note": "these are real GNOME shortcuts — they appear in Settings → \
                                 Keyboard, they work whether or not Orbit is running, and they can \
                                 be edited or removed there too",
                    })
                    .to_string(),
                )
            }

            ("POST", "/desk/shortcuts/set") => {
                let (a, b) = (q("action"), q("binding"));
                if a.is_empty() || b.is_empty() {
                    return Reply::err(
                        400,
                        "need ?action= and ?binding=; GET /desk/shortcuts lists the actions",
                    );
                }
                match shortcuts::save(&a, &b) {
                    Ok(s) => Reply::ok_json(
                        serde_json::json!({
                            "ok": true,
                            "label": s.label,
                            "binding": s.binding,
                            "path": s.path,
                            // Reported rather than done silently: one shortcut per action means an
                            // existing binding is *moved*, and the old key stopping is a surprise
                            // worth naming.
                            "replaced": s.replaced,
                        })
                        .to_string(),
                    ),
                    // A refused accelerator or an unknown action is the caller's (400). A conflict is
                    // the desktop's current state, not a malformed request — 409 says so.
                    Err(e) if e.contains("already bound") => Reply::err(409, e),
                    Err(e) if e.contains("not an Orbit action")
                        || e.contains("everywhere else")
                        || e.contains("add a key")
                        || e.contains("not a modifier")
                        || e.contains("not a key")
                        || e.contains("key combination") =>
                    {
                        Reply::err(400, e)
                    }
                    Err(e) => Reply::err(503, e),
                }
            }

            ("POST", "/desk/shortcuts/delete") => {
                let path = q("path");
                if path.is_empty() {
                    return Reply::err(400, "need ?path=, as listed by GET /desk/shortcuts");
                }
                match shortcuts::delete(&path) {
                    Ok(label) => {
                        Reply::ok_json(serde_json::json!({"ok": true, "deleted": label}).to_string())
                    }
                    Err(e) if e.contains("not a custom-keybinding path")
                        || e.contains("no such shortcut") =>
                    {
                        Reply::err(400, e)
                    }
                    // "was not created by Orbit" is a refusal, not a fault: 403.
                    Err(e) if e.contains("not created by Orbit") || e.contains("will not delete") => {
                        Reply::err(403, e)
                    }
                    Err(e) => Reply::err(503, e),
                }
            }

            (_, "/notifications/excluded") if !post => Reply::ok_json(
                serde_json::json!({
                    "excluded": crate::plugin::notification::excluded_list(),
                    "note": "class `transport` is always withheld from the desktop regardless of this \
                             list, because dismissing a media notification stops the phone's player.",
                })
                .to_string(),
            ),

            ("POST", "/notifications/excluded") => {
                let package = q("package");
                let excluded = !matches!(q("excluded").as_str(), "0" | "false" | "off");
                match crate::plugin::notification::set_excluded(&package, excluded) {
                    Ok(list) => Reply::ok_json(
                        serde_json::json!({"ok": true, "excluded": list}).to_string(),
                    ),
                    Err(e) => Reply::err(400, e),
                }
            }

            // The categoriser's audit trail: every app seen, with the class it was given. The page uses
            // it as the picker's source, so the list is what this machine has actually received rather
            // than a guess at what a phone might send.
            (_, "/notification/labels") => Reply::ok_json(
                serde_json::to_string(&self.shared.notification.labels())
                    .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}")),
            ),

            // ── schedules ───────────────────────────────────────────────────
            //
            // The ten slots live on the ESP, which is the point: they fire with this laptop off. See
            // `integration::esp`'s module note for why that reversed an earlier read-only policy.
            ("POST", "/esp/alarms/set") => {
                let slot = match num("slot") {
                    Some(v) if (0..=9).contains(&v) => v as u8,
                    _ => return Reply::err(400, "need ?slot=0-9"),
                };
                let hour = match num("h") {
                    Some(v) if (0..=23).contains(&v) => v as u8,
                    _ => return Reply::err(400, "need ?h=0-23"),
                };
                let minute = match num("m") {
                    Some(v) if (0..=59).contains(&v) => v as u8,
                    _ => return Reply::err(400, "need ?m=0-59"),
                };
                // A day mask of 0 is legal and means "every day" to nobody — the firmware accepts it and
                // then never fires, which is the trap `BACKLOG.md` records as
                // "d=0 accepted-then-killed-on-reload". Refused here so a schedule cannot be saved in a
                // state that looks armed and is not.
                let days = match num("d") {
                    Some(v) if (1..=127).contains(&v) => v as u8,
                    _ => return Reply::err(
                        400,
                        "need ?d=1-127, a weekday bitmask. Zero is accepted by the firmware and then \
                         never fires, so it is refused here.",
                    ),
                };
                let actions: Vec<u8> = q("a")
                    .split(',')
                    .filter_map(|t| t.trim().parse::<u8>().ok())
                    .filter(|a| *a <= 26)
                    .collect();
                if actions.is_empty() {
                    return Reply::err(
                        400,
                        "need ?a=<comma-separated action ids 0-26>; GET /esp/alarms shows the vocabulary",
                    );
                }
                let enabled = !matches!(q("en").as_str(), "0" | "false" | "off");
                let one_time = matches!(q("ot").as_str(), "1" | "true" | "on");
                match self
                    .esp
                    .save_alarm(slot, enabled, hour, minute, days, one_time, &actions)
                    .await
                {
                    Ok(()) => Reply::ok_json(
                        serde_json::json!({"ok": true, "slot": slot, "actions": actions}).to_string(),
                    ),
                    Err(e) => Reply::err(503, e),
                }
            }

            ("POST", "/esp/alarms/clear") => {
                let slot = match num("slot") {
                    None => None,
                    Some(v) if (0..=9).contains(&v) => Some(v as u8),
                    _ => return Reply::err(400, "?slot=0-9, or omit it to clear every slot"),
                };
                match self.esp.clear_alarm(slot).await {
                    Ok(()) => Reply::ok_json(
                        serde_json::json!({"ok": true, "cleared": slot}).to_string(),
                    ),
                    Err(e) => Reply::err(503, e),
                }
            }

            ("POST", "/esp/relay/set") => {
                let relay = match num("relay") {
                    Some(v) if (1..=3).contains(&v) => v as u8,
                    _ => return Reply::err(400, "need ?relay=1-3"),
                };
                let on = match req.query.get("on").map(|s| s.as_str()) {
                    Some("1") | Some("true") | Some("on") => true,
                    Some("0") | Some("false") | Some("off") => false,
                    _ => return Reply::err(400, "need ?on=true|false"),
                };
                match self.esp.send(Command::SetRelay { relay, on }).await {
                    Ok(()) => Reply::ok_json(
                        serde_json::json!({"ok": true, "relay": relay, "on": on}).to_string(),
                    ),
                    Err(e) => Reply::err(501, e),
                }
            }

            ("POST", "/esp/relay") | ("POST", "/esp/fan") | ("POST", "/esp/dim")
            | ("POST", "/esp/ac") | ("POST", "/esp/wake") => {
                let cmd = match req.path.as_str() {
                    "/esp/relay" => num("relay")
                        .map(|v| Command::ToggleRelay { relay: v.clamp(0, 255) as u8 })
                        .ok_or("need ?relay=1-3"),
                    "/esp/fan" => num("speed")
                        .map(|v| Command::FanSpeed { speed: v.clamp(0, 255) as u8 })
                        .ok_or("need ?speed=0-4"),
                    "/esp/dim" => num("mode")
                        .map(|v| Command::DimMode { mode: v.clamp(0, 255) as u8 })
                        .ok_or("need ?mode=0-2"),
                    "/esp/ac" => num("button")
                        .map(|v| Command::AcButton { button: v.clamp(0, 255) as u8 })
                        .ok_or("need ?button=0-11"),
                    _ => Ok(Command::WakeLaptop),
                };
                match cmd {
                    Err(e) => Reply::err(400, e),
                    Ok(c) => match self.esp.send(c).await {
                        Ok(()) => Reply::ok_json(
                            serde_json::json!({
                                "ok": true,
                                "sent": c,
                                "note": (c == Command::ToggleRelay { relay: 1 }
                                         || matches!(c, Command::ToggleRelay { .. }))
                                    .then_some("this FLIPPED the relay; the device reports no \
                                                state, so calling it again flips it back"),
                            })
                            .to_string(),
                        ),
                        Err(e) => Reply::err(503, e),
                    },
                }
            }

            ("POST", "/esp/action") => match num("id") {
                None => Reply::err(400, "need ?id=0-26"),
                Some(id) if !(0..=26).contains(&id) => {
                    Reply::err(400, format!("action id must be 0-26, got {id}"))
                }
                Some(id) => match Command::from_action_id(id as u8) {
                    Err(e) => Reply::err(400, e),
                    Ok((c, lossy)) => match self.esp.send(c).await {
                        Ok(()) => Reply::ok_json(
                            serde_json::json!({"ok": true, "sent": c, "note": lossy}).to_string(),
                        ),
                        Err(e) => Reply::err(503, e),
                    },
                },
            },

            // ── profiles ────────────────────────────────────────────────────
            (_, "/profiles") => Reply::ok_json(
                serde_json::json!({
                    "active": self.profiles.active(),
                    "profiles": self.profiles.list(),
                })
                .to_string(),
            ),

            ("POST", "/profiles/reload") => Reply::ok_json(
                serde_json::json!({"loaded": self.profiles.reload()}).to_string(),
            ),

            ("POST", "/profile") => {
                let name = q("name");
                if name.is_empty() {
                    return Reply::err(400, "need ?name=; GET /profiles lists them");
                }
                match self.profiles.apply(&name).await {
                    Ok(r) => Reply::ok_json(serde_json::to_string(&r).unwrap_or_default()),
                    Err(e) => Reply::err(404, e),
                }
            }

            // ── phone surfaces ──────────────────────────────────────────────
            ("GET", "/notifications") => Reply::ok_json(
                serde_json::to_string(&self.shared.notification.list()).unwrap_or_default(),
            ),

            ("POST", "/notification") => {
                let (key, action, value) = (q("key"), q("action"), q("value"));
                if key.is_empty() || action.is_empty() {
                    return Reply::err(400, "need ?key= and ?action=");
                }
                match self.shared.notification.act(&key, &action, &value).await {
                    Ok(()) => Reply::ok_json(serde_json::json!({"ok": true}).to_string()),
                    Err(e) => Reply::err(400, e),
                }
            }

            ("GET", "/media") => Reply::ok_json(
                serde_json::to_string(&self.shared.media.snapshot_json().await)
                    .unwrap_or_default(),
            ),

            ("POST", "/media") => {
                let action = q("action");
                let key = q("key");
                let value = num("value");
                match self
                    .shared
                    .media
                    .command(Some(key.as_str()), &action, value)
                    .await
                {
                    Ok(()) => Reply::ok_json(serde_json::json!({"ok": true}).to_string()),
                    Err(e) => Reply::err(400, e),
                }
            }

            ("GET", "/clipboard") => Reply::ok_json(
                serde_json::to_string(&self.shared.clipboard.history()).unwrap_or_default(),
            ),

            ("POST", "/clipboard") => {
                // Body first: query strings end up in shell history and process listings,
                // and a clipboard entry is exactly the kind of thing not to leak there.
                let text = if !req.body.is_empty() { req.body.clone() } else { q("text") };
                if text.is_empty() {
                    return Reply::err(400, "need ?text= or a request body");
                }
                let stored = self.shared.clipboard.ingest_and_forward(&text, "api").await;
                Reply::ok_json(
                    serde_json::json!({
                        "stored": stored,
                        "note": (!stored).then_some(
                            "not stored: a duplicate of the newest entry, over 64 KiB, or \
                             filtered as a credential or one-time code"),
                    })
                    .to_string(),
                )
            }

            ("GET", "/transfers") => Reply::ok_json(
                serde_json::to_string(&self.shared.filetransfer.snapshot_json().await)
                    .unwrap_or_default(),
            ),

            ("POST", "/send") => {
                let path = q("path");
                if path.is_empty() {
                    return Reply::err(400, "need ?path=");
                }
                match self
                    .shared
                    .filetransfer
                    .send_file(std::path::Path::new(&path), None)
                    .await
                {
                    Ok(id) => Reply::ok_json(serde_json::json!({"transfer": id}).to_string()),
                    Err(e) => Reply::err(400, e),
                }
            }

            // ── browser extension ───────────────────────────────────────────
            //
            // Two routes, both POST and both behind the token. See `browser/README.md` for how the
            // extension obtains it: it does not. A native-messaging helper holds the token and is the
            // only thing that speaks to this port, and it will construct requests to these two paths
            // and nothing else. The extension has no `host_permissions` for 127.0.0.1 at all, so a
            // compromised extension cannot reach `/esp/relay` even though it is on loopback.
            ("POST", "/browser/media") => {
                // The focused tab rides along on the media report. Parsed here rather than in
                // `parse_browser_report` because it is not a media tab and has no business in that
                // shape — see `set_active_tab`.
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&req.body) {
                    if let Some(a) = v.get("active").and_then(|a| a.as_object()) {
                        if let Some(url) = a.get("url").and_then(|u| u.as_str()) {
                            // Re-checked here even though the helper already allowlisted it: this is
                            // the last point before a URL becomes a link on somebody's phone.
                            if url.starts_with("http://") || url.starts_with("https://") {
                                self.shared.deskmedia.set_active_tab(
                                    url.to_string(),
                                    a.get("title").and_then(|t| t.as_str()).map(|s| s.to_string()),
                                );
                            }
                        }
                    }
                }
                match crate::plugin::deskmedia::parse_browser_report(&req.body) {
                    Err(e) => Reply::err(400, e),
                    Ok((browser, tabs)) => {
                        let n = self.shared.deskmedia.ingest_browser(browser, tabs).await;
                        Reply::ok_json(serde_json::json!({"ok": true, "tabs": n}).to_string())
                    }
                }
            }

            // A long poll, and POST because it dequeues. It also has to be POST for a second reason:
            // `route` refuses a GET on any non-public path, deliberately, so that a route cannot be
            // both authenticated and reachable by a bare link.
            //
            // `?after=` is the last sequence number the caller handled. Omitting it means "I have just
            // connected", and answers with the current sequence and no commands — see
            // `take_browser_commands` for why replaying is the wrong thing.
            ("POST", "/browser/commands") => {
                let after = req.query.get("after").and_then(|v| v.parse::<u64>().ok());
                // Comfortably inside the server's handler budget in `integration::http`, and long
                // enough that an idle laptop makes one request every 20 s rather than a stream of them.
                let wait = std::time::Duration::from_secs(
                    num("wait").unwrap_or(20).clamp(0, 30) as u64,
                );
                let (seq, commands) =
                    self.shared.deskmedia.take_browser_commands(after, wait).await;
                Reply::ok_json(
                    serde_json::json!({"seq": seq, "commands": commands}).to_string(),
                )
            }

            // ── proximity ───────────────────────────────────────────────────
            (_, "/lock") if !post => Reply::ok_json(
                serde_json::to_string(&self.proximity.status().await).unwrap_or_default(),
            ),

            ("POST", "/lock") => {
                if let Some(g) = num("grace") {
                    self.proximity.set_grace(g.max(0) as u64);
                }
                match req.query.get("on").map(|s| s.as_str()) {
                    Some("true") | Some("1") | Some("on") => self.proximity.set_enabled(true),
                    Some("false") | Some("0") | Some("off") => self.proximity.set_enabled(false),
                    Some(other) => {
                        return Reply::err(400, format!("on must be true or false, got {other:?}"))
                    }
                    None => {}
                }
                Reply::ok_json(
                    serde_json::to_string(&self.proximity.status().await).unwrap_or_default(),
                )
            }

            (_, "/cost") => Reply::ok_json(
                serde_json::to_string(&self.plugins.cost_report().await).unwrap_or_default(),
            ),

            (m, p) => Reply::err(404, format!("no route {m} {p} — GET / lists them")),
        }
    }

    /// Start the HTTP front door. D-Bus is wired separately in `main.rs`.
    pub fn spawn_http(self: &Arc<Self>) {
        let me = self.clone();
        let handler: http::Handler = Arc::new(move |req| {
            let me = me.clone();
            Box::pin(async move { me.route(req).await })
        });
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], HTTP_PORT));
        tokio::spawn(async move {
            if let Err(e) = http::serve(addr, handler).await {
                tracing::error!("automation HTTP API stopped: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The regression. Every one of these paths is a public GET *and* a mutating POST, and the POST
    /// must not inherit the GET's exemption. This shipped broken once and `curl` found it in seconds.
    #[test]
    fn a_post_never_rides_on_a_public_get() {
        for path in ["/desk/prefs", "/notifications/excluded", "/lock"] {
            assert_eq!(Api::gate("GET", path), Gate::Open, "GET {path} should be open");
            assert_eq!(
                Api::gate("POST", path),
                Gate::NeedsToken,
                "POST {path} must still need the token"
            );
        }
    }

    #[test]
    fn public_reads_stay_public() {
        for path in ["/", "/status", "/limitations", "/light", "/light/sources", "/ui", "/cost"] {
            assert_eq!(Api::gate("GET", path), Gate::Open, "{path}");
            assert_eq!(Api::gate("HEAD", path), Gate::Open, "{path}");
        }
    }

    #[test]
    fn private_routes_need_the_token_and_refuse_a_get() {
        for path in ["/esp/relay", "/light/color", "/clipboard", "/send", "/browser/media"] {
            assert_eq!(Api::gate("POST", path), Gate::NeedsToken, "{path}");
            assert_eq!(Api::gate("GET", path), Gate::WrongMethod, "{path}");
        }
    }

    /// The browser extension's own note promises the `/browser/*` routes were never loosened for it.
    #[test]
    fn the_browser_routes_were_never_made_public() {
        assert!(!Api::is_public("/browser/media"));
        assert!(!Api::is_public("/browser/commands"));
    }

    /// An unknown path is private, so a route added without a thought about auth fails closed.
    #[test]
    fn an_unknown_path_fails_closed() {
        assert_eq!(Api::gate("POST", "/something/new"), Gate::NeedsToken);
        assert_eq!(Api::gate("GET", "/something/new"), Gate::WrongMethod);
    }

    /// Neither is a method this server implements, and both would actuate if they were let through as
    /// reads. Anything that is not GET or HEAD is mutating.
    #[test]
    fn other_verbs_count_as_mutating() {
        for m in ["PUT", "DELETE", "PATCH", "OPTIONS", "post", "get"] {
            assert_eq!(Api::gate(m, "/status"), Gate::NeedsToken, "{m}");
        }
    }
}
