//! Capability system — PROJECT_PLAN §3.
//!
//! Two rules, both learned the hard way in Phase 0:
//!   1. Probe, never infer. A version number told us nothing useful; `vainfo`,
//!      `gst-inspect-1.0` and `/sys/kernel/security/lockdown` told us everything.
//!   2. Carry the *reason*. "Unavailable" alone produces bug reports; "Secure Boot
//!      rejects the locally-signed module" produces a fix.

pub mod laptop;
pub mod manifest;

pub use manifest::*;

use tracing::{info, warn};

/// Mutter's private ScreenCast / RemoteDesktop interfaces (§1.5, §1.6).
pub(crate) mod compositor {
    use zbus::Connection;

    #[zbus::proxy(
        interface = "org.gnome.Mutter.ScreenCast",
        default_service = "org.gnome.Mutter.ScreenCast",
        default_path = "/org/gnome/Mutter/ScreenCast"
    )]
    pub trait ScreenCast {
        #[zbus(property)]
        fn version(&self) -> zbus::Result<i32>;
    }

    #[zbus::proxy(
        interface = "org.gnome.Mutter.RemoteDesktop",
        default_service = "org.gnome.Mutter.RemoteDesktop",
        default_path = "/org/gnome/Mutter/RemoteDesktop"
    )]
    pub trait RemoteDesktop {
        // NB: Mutter declares Version as `i` (int32) here but SupportedDeviceTypes
        // as `u`. Getting this wrong returns a silent None — it cost a debugging
        // round in Phase 0.
        #[zbus(property)]
        fn version(&self) -> zbus::Result<i32>;
        #[zbus(property)]
        fn supported_device_types(&self) -> zbus::Result<u32>;
    }

    #[zbus::proxy(
        interface = "org.gnome.Mutter.DisplayConfig",
        default_service = "org.gnome.Mutter.DisplayConfig",
        default_path = "/org/gnome/Mutter/DisplayConfig"
    )]
    pub trait DisplayConfig {
        /// Mutter fires this whenever the layout changes: a cable, a lid, a resolution, a scale.
        ///
        /// Deliberately parameterless, because it is — Mutter carries no payload here and expects the
        /// listener to call `GetCurrentState` again. So a receiver learns only that *something* moved,
        /// which is why `ambient`'s watcher compares the resolved connector rather than acting on the
        /// signal itself: a brightness change emits this too, and restarting a capture for one would
        /// be a visible flicker for nothing.
        #[zbus(signal)]
        fn monitors_changed(&self) -> zbus::Result<()>;

        #[allow(clippy::type_complexity)]
        fn get_current_state(
            &self,
        ) -> zbus::Result<(
            u32,
            Vec<(
                (String, String, String, String),
                Vec<(String, i32, i32, f64, f64, Vec<f64>, std::collections::HashMap<String, zbus::zvariant::OwnedValue>)>,
                std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
            )>,
            Vec<(
                i32, i32, f64, u32, bool,
                Vec<(String, String, String, String)>,
                std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
            )>,
            std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
        )>;
    }

    pub async fn probe(conn: &Connection) -> super::Compositor {
        let mut c = super::Compositor::default();

        if let Ok(p) = ScreenCastProxy::new(conn).await {
            c.screencast_version = p.version().await.ok();
            // RecordVirtual exists from ScreenCast version 3 onward; we verified it
            // working end to end on version 4 (Phase 0). Treat >=3 as capable but
            // only claim it when the interface actually answered.
            c.virtual_monitor = c.screencast_version.is_some_and(|v| v >= 3);
        }
        if let Ok(p) = RemoteDesktopProxy::new(conn).await {
            c.remote_desktop_version = p.version().await.ok();
            c.remote_desktop_device_types = p.supported_device_types().await.ok();
        }
        // Re-probed on demand as well as here — see `probe_monitors`, and the note in
        // `stream::Manager::handle_bulk` about why a boot-time snapshot is not good enough.
        if let Some(m) = probe_monitors(conn).await {
            c.monitors = m;
        }
        c
    }
    /// The connectors Mutter has laid out, primary first, then other active ones, then the rest.
    ///
    /// **Probed live, not cached, and that is the point.** This used to run only inside the
    /// boot-time capability probe, and the resulting list was handed to `stream::Manager` once. A
    /// laptop that starts with an external display and later loses it then keeps answering a mirror
    /// request for `"primary"` with a connector that is no longer attached, and `RecordMonitor`
    /// refuses it as `Unknown monitor`. Measured exactly that on 2026-08-24: the daemon probed
    /// `["HDMI-1", "eDP-1"]` at 07:57 with the monitor plugged in, the machine moved, and every
    /// mirror attempt for the next three hours failed while the network side worked perfectly.
    ///
    /// The ordering — and why it is not the only one — is on [`mirror_order`]. This is a name kept
    /// for the mirror path's callers; anything choosing a monitor for a *reason* should probe the
    /// details and sort them itself, as [`screen_capture_order`] does.
    pub async fn probe_monitors(conn: &zbus::Connection) -> Option<Vec<String>> {
        Some(mirror_order(&probe_monitor_details(conn).await?))
    }

    /// What Mutter knows about one connector, reduced to the four facts anything here needs.
    ///
    /// A struct rather than the raw tuple because the raw tuple is a `((String, String, String,
    /// String), Vec<...>, HashMap<String, OwnedValue>)` and every reader of it has to rediscover
    /// which index means what. It is also the boundary where a property lookup that came back
    /// missing turns into a plain `false` exactly once, rather than at each use.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct MonitorInfo {
        /// The connector name, e.g. `eDP-1` or `HDMI-1`. What `RecordMonitor` wants.
        pub connector: String,
        /// Mutter's own `is-builtin` property: the laptop's own panel.
        ///
        /// **Read from the compositor rather than guessed from the name**, which is the version of
        /// this that would have been written first. `eDP-` and `LVDS-` and `DSI-` are all internal,
        /// `HDMI-` and `DP-` normally are not — but `DP-` is how a laptop's own panel appears on
        /// some hardware, and the prefix list is a thing to keep updating for ever. Mutter already
        /// answers the question.
        pub builtin: bool,
        /// Whether the connector currently carries a logical monitor, i.e. whether anything is
        /// composited on it.
        ///
        /// This is the difference between the two Mutter errors that matter here. A connector that
        /// is listed but inactive — a laptop panel with the lid shut is the everyday case — is
        /// refused by `RecordMonitor` with **`Monitor not active`**, while a name that is not listed
        /// at all is refused with **`Unknown monitor`**. Both are fatal and they call for opposite
        /// fixes, so anything choosing a connector has to be able to tell them apart *before*
        /// asking.
        pub active: bool,
        /// Whether its logical monitor is the primary one.
        pub primary: bool,
        /// The monitor's rectangle in Mutter's **logical** coordinate space, or `None` when it is
        /// not laid out (inactive) or Mutter did not report a current mode for it.
        ///
        /// This exists for one caller and one reason: `RecordArea` takes a rectangle, and the
        /// ambient engine has to use `RecordArea` rather than `RecordMonitor` because a monitor
        /// screencast stops dead under an unredirected fullscreen window. See
        /// `ambient::Ambient::start_screen`.
        ///
        /// **Logical, not device, pixels** — `RecordArea`'s own coordinate space. A 1920x1080 panel
        /// scaled 1.25 is 1536x864 here, and the buffers still arrive at 1920x1080. That asymmetry
        /// is Mutter's and it has bitten `tools/grab-region.py` once already; it costs nothing here
        /// because the grab is downsampled to a fixed grid anyway.
        pub logical: Option<LogicalRect>,
    }

    /// A rectangle in Mutter's logical coordinate space. What `RecordArea` takes.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct LogicalRect {
        pub x: i32,
        pub y: i32,
        pub width: i32,
        pub height: i32,
    }

    /// One D-Bus round trip, every fact both orderings need.
    ///
    /// Split out from [`probe_monitors`] when the ambient engine needed a *different* order from the
    /// mirror path — see [`screen_capture_order`]. Two callers wanting two orderings of the same
    /// query is the signal to return the data and let them sort it, not to add a boolean argument.
    pub async fn probe_monitor_details(conn: &zbus::Connection) -> Option<Vec<MonitorInfo>> {
        let p = DisplayConfigProxy::new(conn).await.ok()?;
        let (_, monitors, logical, _) = p.get_current_state().await.ok()?;

        // Which connectors are laid out, and which of those are primary. `.4` is the logical
        // monitor's `primary` flag and `.5` its connector list; the tuple is Mutter's, not ours, and
        // naming its ten fields to reach two would be worse than the indices.
        let mut active: Vec<String> = Vec::new();
        let mut primary: Vec<String> = Vec::new();
        // Where each connector's logical monitor sits, and how it is scaled and rotated. `.0`/`.1`
        // are x/y, `.2` the scale, `.3` the transform. The size is *not* here — Mutter gives the
        // logical monitor a position but leaves its extent to be derived from the connector's
        // current mode divided by the scale, which is done below.
        let mut placement: Vec<(String, i32, i32, f64, u32)> = Vec::new();
        for l in &logical {
            for c in &l.5 {
                if !active.contains(&c.0) {
                    active.push(c.0.clone());
                }
                if l.4 && !primary.contains(&c.0) {
                    primary.push(c.0.clone());
                }
                placement.push((c.0.clone(), l.0, l.1, l.2, l.3));
            }
        }

        let mut out = Vec::new();
        for m in monitors {
            let connector = m.0 .0;
            // `is-builtin` is absent rather than false on external outputs, so a missing key means
            // "not builtin".
            let builtin = m.2.get("is-builtin").and_then(variant_bool).unwrap_or(false);
            // The mode Mutter is actually driving, which is the only one whose size means anything.
            // `is-current` is absent on every other mode, exactly like `is-builtin` above.
            let current_mode = m
                .1
                .iter()
                .find(|md| md.6.get("is-current").and_then(variant_bool).unwrap_or(false))
                .map(|md| (md.1, md.2));
            let logical = placement
                .iter()
                .find(|p| p.0 == connector)
                .zip(current_mode)
                .map(|((_, x, y, scale, transform), (mw, mh))| {
                    // A scale of 0 has never been observed and would divide by zero; 1.0 is the
                    // answer that is merely wrong rather than fatal.
                    let scale = if *scale > 0.0 { *scale } else { 1.0 };
                    let (mut w, mut h) = (mw as f64 / scale, mh as f64 / scale);
                    // Mutter's transforms: 1/3 are 90/270 and 5/7 their flipped forms. All four
                    // swap the axes, and a rotated external display is common enough (a monitor
                    // stood on its side) that guessing here would be a real bug rather than a
                    // theoretical one.
                    if matches!(*transform, 1 | 3 | 5 | 7) {
                        std::mem::swap(&mut w, &mut h);
                    }
                    LogicalRect {
                        x: *x,
                        y: *y,
                        width: w.round() as i32,
                        height: h.round() as i32,
                    }
                });
            out.push(MonitorInfo {
                active: active.contains(&connector),
                primary: primary.contains(&connector),
                builtin,
                logical,
                connector,
            });
        }
        // A connector Mutter laid out but did not list among the physical monitors should not vanish
        // — it has never been observed, but dropping a name silently is the failure mode this whole
        // module exists to avoid.
        for name in active {
            if !out.iter().any(|m| m.connector == name) {
                let primary = primary.contains(&name);
                let logical = placement.iter().find(|p| p.0 == name).map(|(_, x, y, _, _)| {
                    // No mode to size it from, so only the origin is known. Recorded anyway rather
                    // than dropped: a zero-sized rect is visibly wrong to any caller, where a
                    // missing entry silently looks like an inactive monitor.
                    LogicalRect { x: *x, y: *y, width: 0, height: 0 }
                });
                out.push(MonitorInfo {
                    connector: name,
                    builtin: false,
                    active: true,
                    primary,
                    logical,
                });
            }
        }
        tracing::debug!(monitors = ?out, "probed the monitor layout");
        Some(out)
    }

    /// A `bool` out of one entry of Mutter's `a{sv}` property map.
    ///
    /// Written out rather than `bool::try_from`, and the reason is the same trap this module already
    /// records for `RemoteDesktop`'s `Version`: a wrong-typed read of a D-Bus value returns `None`,
    /// not an error, so a mistake here does not fail — it silently reports **every** monitor as
    /// external, and the only symptom is that a preference stops being applied. `a{sv}` values arrive
    /// as `Value::Bool` when zvariant flattens the variant and as `Value::Value(Bool)` when it does
    /// not, and which one you get depends on the deserialiser's mood about the signature. Accepting
    /// both costs four lines and removes the question.
    fn variant_bool(v: &zbus::zvariant::OwnedValue) -> Option<bool> {
        use zbus::zvariant::Value;
        match &**v {
            Value::Bool(b) => Some(*b),
            Value::Value(inner) => match &**inner {
                Value::Bool(b) => Some(*b),
                _ => None,
            },
            _ => None,
        }
    }

    /// The mirror path's order: primary first, then other active ones, then the rest.
    ///
    /// The order is load-bearing rather than cosmetic. A mirror request for `"primary"` resolves to
    /// `monitors.first()`, and a connector that exists but carries no logical monitor — a built-in
    /// panel with the lid shut, an output the driver still lists — is refused by `RecordMonitor`
    /// with `Monitor not active`. Measured: a laptop whose desktop was entirely on HDMI-1 refused
    /// every mirror because eDP-1 was still listed first, and the message named the monitor rather
    /// than the fact that nothing was on it.
    ///
    /// The inactive ones stay in the list, last: they are worth reporting, and an explicit request
    /// for one is still validated against this list rather than failing as an unknown name.
    ///
    /// **"Primary" is the right question for mirroring and the wrong one for bias lighting**, which
    /// is why there are two of these. A phone asking to mirror wants the screen the user is looking
    /// at, and that is what primary means. See [`screen_capture_order`] for the other one.
    pub fn mirror_order(monitors: &[MonitorInfo]) -> Vec<String> {
        let mut ordered: Vec<String> = Vec::new();
        for pass in [
            |m: &MonitorInfo| m.active && m.primary,
            |m: &MonitorInfo| m.active,
            |_: &MonitorInfo| true,
        ] {
            for m in monitors.iter().filter(|m| pass(m)) {
                if !ordered.contains(&m.connector) {
                    ordered.push(m.connector.clone());
                }
            }
        }
        ordered
    }

    /// The ambient engine's order: **an external display first whenever there is one.**
    ///
    /// ## Why this is not the mirror order
    ///
    /// The strip is physically behind one screen. On this desk that is the Samsung LF24T35 on
    /// HDMI-1; the laptop's own panel is eDP-1 and has no LEDs anywhere near it. So the question
    /// bias lighting is asking is "which monitor is the strip *behind*", and the closest thing to an
    /// answer the compositor can give is "the external one" — a laptop panel is by construction not
    /// the thing a strip is taped to the back of.
    ///
    /// `primary` is a different question with a frequently different answer. It follows where the
    /// user put their panel and their windows, so an external monitor used as a second screen is
    /// commonly *not* primary, and [`mirror_order`] would then hand back `eDP-1` and light the strip
    /// from a screen nobody is looking through it. Ordering by primary looked correct for as long as
    /// the lid happened to be shut, which is how this survived: with only HDMI-1 laid out it is
    /// primary by default, so both orderings agreed and the bug was invisible.
    ///
    /// ## The order, and what each rung is for
    ///
    /// 1. **Active and external.** What the user asked for. Primary first among several, so a
    ///    two-monitor desk is at least stable rather than dependent on Mutter's listing order.
    /// 2. **Active and built-in.** The laptop on its own, lid up, no external display — capture the
    ///    only screen there is rather than refuse.
    /// 3. **Everything else**, external before built-in. None of these can actually be captured:
    ///    they are inactive, and `RecordMonitor` answers `Monitor not active`. They stay in the list
    ///    so that an explicit `ORBIT_SCREEN_MONITOR` naming one is validated as *known* and fails
    ///    with that specific reason, rather than being reported as a name this machine does not
    ///    have. The two errors send you to opposite places — open the lid, versus fix the typo.
    ///
    /// Pure, and separate from the D-Bus call, because every interesting case here is a monitor
    /// layout that is a nuisance to reproduce by hand: lid shut, two externals, an output listed but
    /// dark. A function taking a `Vec` can be given all of them in a test.
    pub fn screen_capture_order(monitors: &[MonitorInfo]) -> Vec<String> {
        let mut ordered: Vec<String> = Vec::new();
        for pass in [
            |m: &MonitorInfo| m.active && !m.builtin && m.primary,
            |m: &MonitorInfo| m.active && !m.builtin,
            |m: &MonitorInfo| m.active,
            |m: &MonitorInfo| !m.builtin,
            |_: &MonitorInfo| true,
        ] {
            for m in monitors.iter().filter(|m| pass(m)) {
                if !ordered.contains(&m.connector) {
                    ordered.push(m.connector.clone());
                }
            }
        }
        ordered
    }
}

/// Probe everything. Concurrent where possible; a failing probe degrades one
/// capability rather than aborting the manifest.
pub async fn probe_laptop(conn: &zbus::Connection) -> LaptopManifest {
    let lockdown = laptop::probe_lockdown().await;

    let (compositor, codecs, media, audio, ambient, virtual_camera) = tokio::join!(
        compositor::probe(conn),
        laptop::probe_codecs(),
        laptop::probe_media(),
        laptop::probe_audio(),
        laptop::probe_ambient(),
        laptop::probe_virtual_camera(lockdown),
    );

    let hostname = tokio::fs::read_to_string("/etc/hostname")
        .await
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let kernel = tokio::fs::read_to_string("/proc/sys/kernel/osrelease")
        .await
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into());

    let m = LaptopManifest {
        hostname,
        kernel,
        lockdown,
        session_type,
        compositor,
        codecs,
        media,
        virtual_camera,
        audio,
        ambient,
        clipboard_bridge_connected: false, // set when the Shell extension registers
    };

    info!(
        session = %m.session_type,
        screencast = ?m.compositor.screencast_version,
        monitors = ?m.compositor.monitors,
        h264_lp = m.codecs.h264_encode_lowpower,
        "capability probe complete"
    );
    for l in m.limitations() {
        warn!("limitation: {l}");
    }
    m
}

#[cfg(test)]
mod tests {
    use super::compositor::{mirror_order, screen_capture_order, MonitorInfo};

    /// The layouts, named. Built by hand rather than captured from D-Bus because the whole point is
    /// the ones that are a nuisance to arrange: a lid shut, two externals, an output listed but dark.
    fn m(connector: &str, builtin: bool, active: bool, primary: bool) -> MonitorInfo {
        MonitorInfo { connector: connector.into(), builtin, active, primary, logical: None }
    }

    /// This desk, as `GetCurrentState` actually reported it on 2026-08-25: the Samsung LF24T35 on
    /// HDMI-1 carrying the only logical monitor, and eDP-1 listed but dark because the lid is shut.
    fn lid_shut() -> Vec<MonitorInfo> {
        vec![m("eDP-1", true, false, false), m("HDMI-1", false, true, true)]
    }

    /// Both screens on, and the *laptop* is primary — which is the ordinary way to use an external
    /// monitor as a second screen, and the layout the old code got wrong.
    fn both_on_laptop_primary() -> Vec<MonitorInfo> {
        vec![m("eDP-1", true, true, true), m("HDMI-1", false, true, false)]
    }

    /// **The bug, stated as a test.** The strip is behind the external monitor, so screen mode must
    /// choose it even when the laptop panel is primary.
    ///
    /// This is the case that separates the two orderings, and the reason the old code survived: with
    /// the lid shut there is only one logical monitor and it is primary by default, so "primary" and
    /// "external" agree and picking either looks correct. Open the lid — or dock — and they diverge,
    /// and the strip lights from a screen nobody is looking through it.
    #[test]
    fn screen_mode_prefers_the_external_monitor_even_when_the_laptop_is_primary() {
        let layout = both_on_laptop_primary();
        assert_eq!(screen_capture_order(&layout).first().unwrap(), "HDMI-1");
        // And the mirror path must be unaffected: a phone asking to mirror wants the primary screen,
        // which is a different question with a different right answer.
        assert_eq!(mirror_order(&layout).first().unwrap(), "eDP-1");
    }

    /// With the lid shut the two orderings must agree, because there is only one screen with anything
    /// on it. Pinned so a change to either ordering cannot quietly break the everyday layout.
    #[test]
    fn a_shut_lid_leaves_only_the_external_monitor_to_follow() {
        assert_eq!(screen_capture_order(&lid_shut()), vec!["HDMI-1", "eDP-1"]);
        assert_eq!(mirror_order(&lid_shut()), vec!["HDMI-1", "eDP-1"]);
    }

    /// The laptop on its own must still work. Preferring external is a preference, not a requirement,
    /// and refusing to light anything because there is no second monitor would be a regression from
    /// the behaviour that already worked.
    #[test]
    fn the_built_in_panel_is_used_when_it_is_the_only_screen() {
        let only_laptop = vec![m("eDP-1", true, true, true)];
        assert_eq!(screen_capture_order(&only_laptop), vec!["eDP-1"]);

        // An external connector that is listed but dark — a monitor plugged in and switched off —
        // must not beat the panel that is actually showing something.
        let dark_external =
            vec![m("eDP-1", true, true, true), m("HDMI-1", false, false, false)];
        assert_eq!(screen_capture_order(&dark_external).first().unwrap(), "eDP-1");
    }

    /// Inactive connectors must stay in the list, last, and never be chosen over an active one.
    ///
    /// They are unusable — `RecordMonitor` answers `Monitor not active` — but dropping them would
    /// turn an explicit `ORBIT_SCREEN_MONITOR=DP-2` into "this machine does not have that monitor",
    /// which sends the reader to look for a typo instead of at the display's power button. The two
    /// Mutter errors call for opposite fixes, so the distinction has to survive this function.
    #[test]
    fn inactive_connectors_are_listed_last_but_are_still_listed() {
        let layout = vec![
            m("eDP-1", true, false, false),
            m("HDMI-1", false, true, true),
            m("DP-2", false, false, false),
        ];
        let order = screen_capture_order(&layout);
        assert_eq!(order.first().unwrap(), "HDMI-1", "the only active screen must come first");
        assert_eq!(order.len(), 3, "nothing may be dropped: {order:?}");
        for name in ["eDP-1", "DP-2"] {
            assert!(order.contains(&name.to_string()), "{name} vanished from {order:?}");
        }
        // Every active connector precedes every inactive one.
        let first_inactive = order.iter().position(|c| c != "HDMI-1").unwrap();
        assert_eq!(first_inactive, 1);
    }

    /// Two external monitors is the layout no ordering can get right on its own — the strip is behind
    /// one of them and nothing in the protocol says which. Primary is the best available tiebreak, and
    /// the order must at least be *stable* rather than dependent on Mutter's listing order, so that
    /// `ORBIT_SCREEN_MONITOR` is being set against a predictable default.
    #[test]
    fn two_externals_break_the_tie_on_primary_and_do_so_consistently() {
        let a = vec![
            m("HDMI-1", false, true, false),
            m("DP-1", false, true, true),
            m("eDP-1", true, true, false),
        ];
        let mut reversed = a.clone();
        reversed.reverse();
        assert_eq!(screen_capture_order(&a).first().unwrap(), "DP-1");
        assert_eq!(screen_capture_order(&reversed).first().unwrap(), "DP-1");
        // The built-in panel comes after both externals however the list arrives.
        for layout in [&a, &reversed] {
            let order = screen_capture_order(layout);
            assert_eq!(order.last().unwrap(), "eDP-1", "got {order:?}");
        }
    }

    /// No monitors at all must be an empty list rather than a panic or an invented name. It happens:
    /// `GetCurrentState` on a session that is shutting down has returned nothing.
    #[test]
    fn an_empty_layout_is_empty_rather_than_a_guess() {
        assert!(screen_capture_order(&[]).is_empty());
        assert!(mirror_order(&[]).is_empty());
    }
}
