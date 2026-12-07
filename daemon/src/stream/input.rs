//! Virtual input via Mutter RemoteDesktop — T23.
//!
//! This is the highest-consequence feature in the project. Everything else moves information;
//! this moves *control*. A bug here does not lose a notification, it types into whatever window
//! happens to be focused. So:
//!
//! * **It is off by default** and must be enabled deliberately, like proximity lock (§T18).
//! * **Only a paired device can reach it**, because the bulk and control planes both require the
//!   pinned certificate.
//! * **Every event is rate-limited**, so a malfunctioning or malicious peer cannot flood the
//!   compositor faster than a person could act.
//!
//! ## Keysyms, not keycodes — and why that matters *on this machine*
//!
//! Mutter offers both `NotifyKeyboardKeycode` (a raw evdev code) and `NotifyKeyboardKeysym`
//! (a logical symbol). This project uses keysyms, and the reason is specific rather than
//! stylistic.
//!
//! `keyd` is running here, remapping keys at the evdev layer — *below* the compositor. Injected
//! input enters *at* the compositor, so it bypasses keyd entirely. That makes keycodes
//! asymmetric: pressing a physical key produces whatever keyd decided, while injecting the same
//! keycode produces whatever the unmapped keyboard would have. The two disagree, silently, and
//! only for the keys keyd touches.
//!
//! A keysym says "the letter a" rather than "the switch at position 30", so it is unaffected.
//! `key_code` exists for the cases that genuinely need a physical key, and carries this warning.
//!
//! ## Absolute coordinates need an associated ScreenCast session
//!
//! `NotifyPointerMotionAbsolute` and the touch calls take a *stream* path, because a coordinate
//! is meaningless without knowing which screen it is on. That stream has to come from a
//! ScreenCast session created with `remote-desktop-session-id` set to this session's id.
//!
//! Three traps in that association, all found by trying it:
//!
//! 1. **Do not call `Start` on the associated ScreenCast session.** Starting the RemoteDesktop
//!    session starts it. Calling it directly fails with `Must be started from remote desktop
//!    session`, which does not hint that the fix is to do *less*.
//! 2. **Without an association, absolute and touch events cannot work at all** — only relative
//!    motion, buttons, scroll and keys. `open_relative_only` exists for that case and says so.
//! 3. **The association cannot be released on its own, and it is visible while it exists.**
//!    Calling `Stop` on the associated ScreenCast session is refused symmetrically with the trap
//!    above — `Must be stopped from remote desktop session` — so the *only* way to give it back is
//!    to stop the whole RemoteDesktop session, which takes the ScreenCast session and its stream
//!    with it. Measured on GNOME 50.4, 20 Aug 2026, by driving Mutter directly.
//!
//! ## The association is what lights GNOME's screen-sharing indicator
//!
//! An associated `RecordMonitor` session is a live screen capture as far as Mutter is concerned,
//! whether or not anyone ever reads its PipeWire node — and this code never does, it only wants
//! the stream path so a coordinate means something. Mutter hands the shell a remote-access handle
//! for it, which is the top-bar indicator with the "Stop" item in it.
//!
//! So an absolute-capable session opened for the whole life of the daemon means the indicator is
//! lit for the whole life of the daemon. That was the bug behind "the laptop keeps mirroring after
//! the phone stops looking": the mirror's own ScreenCast session did end, and this one — opened at
//! startup from the remembered `orbitctl input on` — did not. An indicator that is always on says
//! nothing, which is the same argument `plugin::screenmirror` makes about its announcement.
//!
//! [`rebind`] is the answer: the association follows the capture, so absolute positioning exists
//! exactly while a screen is being mirrored and the indicator means what it says.
//!
//! ## Mutter destroys the session and tells nobody
//!
//! Raising the screen shield reaps every RemoteDesktop session, and there is no signal for it. This
//! process keeps its path, and from then on every single injected event comes back
//!
//! ```text
//! NotifyPointerAxisDiscrete failed: org.freedesktop.DBus.Error.UnknownMethod:
//! Object does not exist at path "/org/gnome/Mutter/RemoteDesktop/Session/u73"
//! ```
//!
//! while `orbitctl input` went on reporting `enabled: true, bound: relative, dropped_events: 0`.
//! The phone's trackpad and every mirror touch stopped working and the status command insisted they
//! had not, which is the worst shape a bug can have.
//!
//! Reproduced 21 Aug 2026 on GNOME 50.4 without locking anything: with
//! `org.gnome.desktop.screensaver lock-enabled false`, one `org.gnome.ScreenSaver.SetActive true`
//! is enough — the session object disappears from `busctl --user tree
//! org.gnome.Mutter.RemoteDesktop` the moment the shield goes up, so it is the shield and not the
//! password prompt that does the reaping. Idle blanking therefore breaks input just as thoroughly
//! as a deliberate lock, which is why this could go unnoticed for so long: nobody was doing
//! anything at the time.
//!
//! Recovery cannot happen *during* the blank, and that is fine. Mutter refuses `CreateSession`
//! outright while the shield is up — `org.freedesktop.DBus.Error.Failed: Session creation
//! inhibited`, measured in the same run — so the reopen lands on the first event after the screen
//! comes back, which is the first moment anyone could have wanted it. Until then the peer is told
//! about the inhibition instead of about a path that does not exist, which is the more useful of
//! the two truths.
//!
//! Two answers, and they are separate on purpose:
//!
//! * **The Mutter objects a session is made of are replaceable underneath it.** See [`Live`] and
//!   `reopen`. The retry rule is the one `integration::phone_control` arrived at for the same class
//!   of bug — resend only when the failure *proves* nothing was delivered. See
//!   `proves_nothing_ran`.
//! * **[`VirtualInput::status`] verifies instead of remembering.** Everything it used to report was
//!   this process's own bookkeeping, all of it still true and all of it beside the point.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use zbus::zvariant::{OwnedObjectPath, Value};

const RD: &str = "org.gnome.Mutter.RemoteDesktop";
const RD_PATH: &str = "/org/gnome/Mutter/RemoteDesktop";
const RD_SESSION: &str = "org.gnome.Mutter.RemoteDesktop.Session";
const SC: &str = "org.gnome.Mutter.ScreenCast";
const SC_PATH: &str = "/org/gnome/Mutter/ScreenCast";
const SC_SESSION: &str = "org.gnome.Mutter.ScreenCast.Session";

/// evdev button codes. Named because `0x110` in a log line tells nobody anything.
pub const BTN_LEFT: i32 = 0x110;
pub const BTN_RIGHT: i32 = 0x111;
pub const BTN_MIDDLE: i32 = 0x112;

/// Ceiling on injected events per second.
///
/// 500/s is far above human input — a fast typist is ~10 keys/s and a mouse reports at 125 Hz —
/// and far below what would wedge the compositor. It exists so that a peer stuck in a loop
/// degrades into "input is sluggish" rather than "the desktop is unusable and I cannot get to a
/// terminal to stop it".
const MAX_EVENTS_PER_SEC: u64 = 500;

/// The one live session, shared between the D-Bus surface that opens and closes it, the plugin
/// that applies the phone's events, and the stream manager that rebinds it. `None` means virtual
/// input has never been enabled this run.
pub type Handle = Arc<tokio::sync::RwLock<Option<Arc<VirtualInput>>>>;

/// What a session's coordinates are relative to — and therefore whether it holds a ScreenCast
/// session at all.
///
/// Compared rather than merely reported: [`rebind`] uses it to decide whether the session in hand
/// already matches what is being captured, so that the common case costs nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    /// No screencast association: relative motion, buttons, scroll and keys. No capture
    /// indicator either, because there is nothing for Mutter to report.
    Relative,
    /// An existing screen, by connector name. Coordinates are that monitor's stream pixels.
    Monitor(String),
    /// A new virtual monitor — phone-as-second-monitor, where touches land on the phone's own
    /// screen rather than on the laptop's.
    Virtual,
}

/// The Mutter objects a session is made of right now.
///
/// Behind one lock and replaced as one unit, because a stream path only means anything for the
/// session path it was created with: pairing a freshly created session with the previous
/// incarnation's stream would aim touches at a stream that no longer exists.
#[derive(Clone)]
struct Live {
    session: OwnedObjectPath,
    /// Present only when a ScreenCast session was associated. Absolute and touch events need it.
    stream: Option<String>,
    /// Which incarnation these paths are. An event that failed on generation N and finds N+1 already
    /// installed does not reopen: a concurrent event has done it, and two reopens leak a session
    /// owned by nothing in exactly the way [`rebind`] describes.
    generation: u64,
}

pub struct VirtualInput {
    conn: zbus::Connection,
    /// Replaced in place when Mutter reaps the session — see the module note. Deliberately not
    /// something the caller swaps: an `Arc<VirtualInput>` taken at the start of something long, and
    /// [`VirtualInput::type_text`] walks a string one keysym at a time, keeps working across a
    /// reopen instead of holding a corpse for the rest of the call.
    live: tokio::sync::RwLock<Live>,
    bound: Bound,
    enabled: Arc<AtomicBool>,
    /// Simple token bucket, refilled by wall clock.
    events_this_second: AtomicU64,
    second_started_ms: AtomicU64,
    dropped: AtomicU64,
    /// How many times Mutter's half has been re-created under this session. Reported, because
    /// "input stopped after the screen blanked" and "input reopened itself twice today" are the
    /// same event and only one of them is diagnosable.
    reopens: AtomicU64,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Map a Unicode character to an X11 keysym.
///
/// ASCII and Latin-1 map to themselves; everything above that uses the
/// `0x01000000 + codepoint` form. This is the standard rule and is what lets arbitrary text —
/// including emoji, which notification replies are full of — be typed without a keymap table.
pub fn char_to_keysym(c: char) -> u32 {
    let cp = c as u32;
    match cp {
        // Tab, Return and Backspace have dedicated keysyms; the control codes do not work.
        0x09 => 0xff09,
        0x0a | 0x0d => 0xff0d,
        0x08 => 0xff08,
        0x20..=0xff => cp,
        _ => 0x0100_0000 + cp,
    }
}

/// Create and start a session with a ScreenCast association, returning both paths.
///
/// Factored out of [`VirtualInput::open`] because `reopen` needs this exact sequence and not a
/// subset of it: the association has to exist before `Start` (trap 1 in the module note), so
/// re-creating the session means re-creating the association too.
async fn create_absolute(
    conn: &zbus::Connection,
    monitor: Option<&str>,
) -> anyhow::Result<Live> {
    let rd = zbus::Proxy::new(conn, RD, RD_PATH, RD).await?;
    let session_path: OwnedObjectPath = rd.call("CreateSession", &()).await?;
    let session = zbus::Proxy::new(conn, RD, session_path.clone(), RD_SESSION).await?;
    let session_id: String = session.get_property("SessionId").await?;

    // Associate a ScreenCast session so coordinates mean something.
    let sc = zbus::Proxy::new(conn, SC, SC_PATH, SC).await?;
    let mut opts = std::collections::HashMap::<&str, Value>::new();
    opts.insert("remote-desktop-session-id", Value::Str(session_id.as_str().into()));
    // The returned path is not kept: it cannot be stopped on its own (trap 3 in the module
    // note), and it goes away with the RemoteDesktop session that owns it.
    let sc_session_path: OwnedObjectPath = sc.call("CreateSession", &(opts,)).await?;
    let sc_session = zbus::Proxy::new(conn, SC, sc_session_path, SC_SESSION).await?;

    let mut props = std::collections::HashMap::<&str, Value>::new();
    props.insert("cursor-mode", Value::U32(1)); // embedded; see screencast.rs
    let stream: OwnedObjectPath = match monitor {
        Some(m) => sc_session.call("RecordMonitor", &(m, props)).await?,
        None => sc_session.call("RecordVirtual", &(props,)).await?,
    };

    // ONLY the RemoteDesktop session is started. See the module note — starting the
    // ScreenCast one directly fails with a message that suggests the opposite fix.
    session.call::<_, _, ()>("Start", &()).await?;

    Ok(Live {
        session: session_path,
        stream: Some(stream.as_str().to_string()),
        generation: 0,
    })
}

/// Create and start a session with no association. Counterpart of [`create_absolute`].
async fn create_relative(conn: &zbus::Connection) -> anyhow::Result<Live> {
    let rd = zbus::Proxy::new(conn, RD, RD_PATH, RD).await?;
    let session_path: OwnedObjectPath = rd.call("CreateSession", &()).await?;
    let session = zbus::Proxy::new(conn, RD, session_path.clone(), RD_SESSION).await?;
    session.call::<_, _, ()>("Start", &()).await?;
    Ok(Live { session: session_path, stream: None, generation: 0 })
}

/// Does this D-Bus error name prove the call never ran?
///
/// Only an error *reply* from the object registry does, and that is the whole basis for resending.
/// `UnknownMethod` is what the bus answers for a path that is not there — measured 21 Aug 2026 on a
/// session Mutter had reaped, identically for `NotifyPointerAxisDiscrete` and for a
/// `Properties.Get`: `org.freedesktop.DBus.Error.UnknownMethod: Object does not exist at path
/// "/org/gnome/Mutter/RemoteDesktop/Session/u73"`. The method names in this file are fixed and are
/// known to work, so on this interface `UnknownMethod` can only mean the object has gone.
///
/// Names are matched, not messages: the message is a compositor's prose and not a contract.
///
/// What is deliberately *absent* matters as much. A timeout, a dropped connection, or anything
/// Mutter refused on its own account may have injected the event before failing, and resending a
/// button press that landed is a double click nobody asked for. That is this file's version of the
/// distinction `integration::phone_control` draws between a failed write and a failed flush.
fn proves_nothing_ran(error_name: &str) -> bool {
    matches!(
        error_name,
        "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.UnknownObject"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            // gnome-shell itself restarted, taking every session with it. Reopening will fail too
            // until it is back, which is the honest answer rather than a stuck one.
            | "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner"
    )
}

impl VirtualInput {
    fn wrap(conn: &zbus::Connection, live: Live, bound: Bound) -> Arc<Self> {
        Arc::new(Self {
            conn: conn.clone(),
            live: tokio::sync::RwLock::new(live),
            bound,
            enabled: Arc::new(AtomicBool::new(false)),
            events_this_second: AtomicU64::new(0),
            second_started_ms: AtomicU64::new(now_ms()),
            dropped: AtomicU64::new(0),
            reopens: AtomicU64::new(0),
        })
    }

    /// Open a session with absolute positioning, by associating a ScreenCast stream.
    ///
    /// `monitor` is a connector name from the capability manifest, or `None` for a virtual
    /// monitor — which is what phone-as-second-monitor wants, since touches then land on the
    /// phone's own screen rather than on the laptop's.
    pub async fn open(
        conn: &zbus::Connection,
        monitor: Option<&str>,
    ) -> anyhow::Result<Arc<Self>> {
        let live = create_absolute(conn, monitor).await?;
        tracing::info!(
            monitor = monitor.unwrap_or("<virtual>"),
            "virtual input session started (absolute positioning available)"
        );
        Ok(Self::wrap(
            conn,
            live,
            match monitor {
                Some(m) => Bound::Monitor(m.to_string()),
                None => Bound::Virtual,
            },
        ))
    }

    /// Open without absolute positioning.
    ///
    /// Cheaper — no screencast, no virtual monitor — and enough for a trackpad-style
    /// controller. Absolute and touch calls return a reason explaining what is missing rather
    /// than failing obscurely.
    pub async fn open_relative_only(conn: &zbus::Connection) -> anyhow::Result<Arc<Self>> {
        let live = create_relative(conn).await?;
        tracing::info!("virtual input session started (relative only)");
        Ok(Self::wrap(conn, live, Bound::Relative))
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        if on {
            tracing::warn!(
                "virtual input ENABLED — a paired device can now control this desktop"
            );
        } else {
            tracing::info!("virtual input disabled");
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Whether absolute and touch events are possible at all.
    ///
    /// Derived from the binding rather than read out of the current incarnation, which keeps it a
    /// cheap synchronous answer. The two cannot disagree: only `Relative` is created without a
    /// stream, and a reopen that could not re-create one leaves the previous incarnation in place.
    pub fn has_absolute(&self) -> bool {
        !matches!(self.bound, Bound::Relative)
    }

    /// How many times Mutter's half of this session has been re-created under it.
    pub fn reopens(&self) -> u64 {
        self.reopens.load(Ordering::Relaxed)
    }

    /// What this session's absolute coordinates are relative to.
    pub fn bound(&self) -> &Bound {
        &self.bound
    }

    pub fn dropped_events(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Gate every event: consent first, then rate.
    fn allow(&self) -> Result<(), String> {
        if !self.is_enabled() {
            return Err(
                "virtual input is switched off. It is off by default because it is remote \
                 control of this desktop, not a data feature. Enable it with \
                 `orbitctl input on`."
                    .into(),
            );
        }
        let now = now_ms();
        let started = self.second_started_ms.load(Ordering::Relaxed);
        if now.saturating_sub(started) >= 1000 {
            self.second_started_ms.store(now, Ordering::Relaxed);
            self.events_this_second.store(0, Ordering::Relaxed);
        }
        let n = self.events_this_second.fetch_add(1, Ordering::Relaxed);
        if n >= MAX_EVENTS_PER_SEC {
            let d = self.dropped.fetch_add(1, Ordering::Relaxed);
            // Logged once per burst rather than per event, or the log becomes the flood.
            if d % MAX_EVENTS_PER_SEC == 0 {
                tracing::warn!(
                    dropped = d + 1,
                    "virtual input rate limit hit ({MAX_EVENTS_PER_SEC}/s); dropping events"
                );
            }
            return Err(format!(
                "rate limit: more than {MAX_EVENTS_PER_SEC} input events per second"
            ));
        }
        Ok(())
    }

    /// Send one event to Mutter, re-creating the session first if Mutter has already destroyed it.
    ///
    /// `build` is handed the current incarnation rather than a body being passed in, because the
    /// stream path is part of the body of the absolute and touch calls and a reopen changes it —
    /// building the body once and resending it would aim the second attempt at a stream that had
    /// just been replaced.
    ///
    /// **One bounded retry, and only for the failure that proves nothing was injected.** Same rule
    /// and same reasoning as `integration::phone_control::Resident::run`: an `UnknownMethod` reply
    /// here, like a write onto an already-closed pipe there, is an answer given *instead of* doing
    /// the work, so resending cannot double it. Everything else is reported and not resent — see
    /// `proves_nothing_ran` for what that excludes and why.
    ///
    /// The rate limiter is charged once, at the top. The retry is the same event, not a second one,
    /// and charging it twice would make a reap show up as phantom `dropped_events`.
    async fn dispatch<B, F>(&self, method: &str, build: F) -> Result<(), String>
    where
        F: Fn(&Live) -> Result<B, String>,
        B: serde::ser::Serialize + zbus::zvariant::DynamicType,
    {
        self.allow()?;
        let mut live = self.live.read().await.clone();
        for attempt in 0..2u32 {
            let body = build(&live)?;
            let p = zbus::Proxy::new(&self.conn, RD, live.session.clone(), RD_SESSION)
                .await
                .map_err(|e| format!("cannot reach the input session: {e}"))?;
            match p.call::<_, _, ()>(method, &body).await {
                Ok(()) => return Ok(()),
                Err(zbus::Error::MethodError(name, detail, msg))
                    if attempt == 0 && proves_nothing_ran(name.as_str()) =>
                {
                    live = self
                        .reopen(live.generation, &zbus::Error::MethodError(name, detail, msg))
                        .await?;
                }
                Err(e) => return Err(format!("{method} failed: {e}")),
            }
        }
        // Unreachable: the loop either returns or reopens once and then cannot take the
        // `attempt == 0` arm again. Spelled out rather than `unreachable!` for the reason
        // `phone_control::Resident::run` spells its own out — a panic here would take the daemon
        // down over a mouse move.
        Err(format!("{method} failed: the input session could not be re-established"))
    }

    /// Re-create Mutter's half of this session, keeping ours.
    ///
    /// ## Why recovery lives here and not where the handle is owned
    ///
    /// `main` owns the `Handle` and [`rebind`] already swaps what is in it, so replacing the whole
    /// `VirtualInput` on a reap was the obvious first shape. It is worse in two ways. Every call
    /// site would have to opt in, and one that forgot would silently keep the exact invisible bug
    /// this exists to remove — there are fourteen of them across `plugin::input` and the D-Bus
    /// surface. And a caller that took an `Arc` at the start of something long would hold the dead
    /// session for the rest of it; [`VirtualInput::type_text`] walks a string one keysym at a time,
    /// so a reap mid-string would lose every remaining character rather than one.
    ///
    /// What callers actually depend on is the consent flag, the binding and the counters. All of
    /// those are ours and survive untouched. Only Mutter's objects are replaced, at the granularity
    /// of a single injected event, which is exactly the granularity at which "nothing was
    /// delivered" is provable.
    ///
    /// The binding is re-created as it was, because that is what `bound` promises whoever reads the
    /// status. For `Virtual` that means a genuinely new virtual monitor: right for the explicit
    /// `orbitctl input on virtual` case, and harmless for a mirror, whose own capture died in the
    /// same reap and whose teardown rebinds to `Relative` moments later.
    ///
    /// The old objects are not stopped. They are gone — that is what brought us here — and `Stop`
    /// on a removed path is one more `UnknownMethod`.
    ///
    /// The D-Bus round trip happens under the write lock, deliberately, for the reason [`rebind`]
    /// records at length: with the check and the create as separate steps, two events discovering
    /// the same reap both created a session and one was left owned by nothing.
    async fn reopen(&self, failed: u64, why: &zbus::Error) -> Result<Live, String> {
        let mut live = self.live.write().await;
        // Another event got here while this one waited for the lock, and its replacement is as good
        // as the one this call would make.
        if live.generation != failed {
            return Ok(live.clone());
        }
        let made = match &self.bound {
            Bound::Relative => create_relative(&self.conn).await,
            Bound::Monitor(m) => create_absolute(&self.conn, Some(m.as_str())).await,
            Bound::Virtual => create_absolute(&self.conn, None).await,
        };
        let fresh = made.map_err(|e| {
            format!(
                "the compositor destroyed the input session ({why}) and reopening it failed: {e}"
            )
        })?;
        *live = Live { generation: failed + 1, ..fresh };
        let n = self.reopens.fetch_add(1, Ordering::Relaxed) + 1;
        // `warn`, and unconditional: this fires once per reap rather than once per event, and it is
        // the only record that the screen having blanked cost the user nothing.
        tracing::warn!(
            bound = ?self.bound,
            reopens = n,
            session = %live.session,
            "the compositor had destroyed the virtual input session; reopened it and resent the event"
        );
        Ok(live.clone())
    }

    /// Is Mutter's half of this session still there? Injects nothing.
    ///
    /// A plain `org.freedesktop.DBus.Properties.Get` on the session path, as a method call rather
    /// than through zbus's property cache — a cached answer is precisely the stale belief this
    /// exists to replace. `busctl` measured ten of these at 124 ms total including spawning
    /// `busctl` ten times, so the round trip itself is well under a millisecond.
    ///
    /// It deliberately does not repair anything. A diagnostic with a side effect cannot be used to
    /// diagnose, and there is nothing to gain by repairing here: the next injected event reopens the
    /// session on its own.
    pub async fn liveness(&self) -> Result<(), String> {
        let session = self.live.read().await.session.clone();
        let p = zbus::Proxy::new(&self.conn, RD, session, "org.freedesktop.DBus.Properties")
            .await
            .map_err(|e| format!("cannot reach the input session: {e}"))?;
        p.call::<_, _, zbus::zvariant::OwnedValue>("Get", &(RD_SESSION, "SessionId"))
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn notify<B>(&self, method: &str, body: &B) -> Result<(), String>
    where
        B: serde::ser::Serialize + zbus::zvariant::DynamicType + Clone,
    {
        // The body of these calls does not mention the session's stream, so it is the same on both
        // attempts. `Clone` rather than a reference because `dispatch` may build it twice.
        self.dispatch(method, |_| Ok(body.clone())).await
    }

    /// Press or release a logical symbol. The preferred keyboard entry point — see the module
    /// note on keyd.
    pub async fn key_sym(&self, keysym: u32, pressed: bool) -> Result<(), String> {
        self.notify("NotifyKeyboardKeysym", &(keysym, pressed)).await
    }

    /// Press or release a raw evdev keycode.
    ///
    /// **Asymmetric with physical keys on this machine.** `keyd` remaps below the compositor and
    /// injected input enters above it, so this bypasses the remapping that a real key press goes
    /// through. Use [`key_sym`] unless a specific physical key is genuinely what is meant.
    pub async fn key_code(&self, keycode: u32, pressed: bool) -> Result<(), String> {
        self.notify("NotifyKeyboardKeycode", &(keycode, pressed)).await
    }

    /// Type a string, one keysym at a time.
    ///
    /// Deliberately paced. Injecting a long string as fast as D-Bus allows drops characters in
    /// applications that read input on a frame boundary — Electron ones especially — and the
    /// result is text that is subtly wrong rather than obviously broken.
    pub async fn type_text(&self, text: &str) -> Result<usize, String> {
        let mut sent = 0usize;
        for c in text.chars() {
            let ks = char_to_keysym(c);
            self.key_sym(ks, true).await?;
            tokio::time::sleep(std::time::Duration::from_millis(4)).await;
            self.key_sym(ks, false).await?;
            tokio::time::sleep(std::time::Duration::from_millis(4)).await;
            sent += 1;
        }
        Ok(sent)
    }

    pub async fn pointer_relative(&self, dx: f64, dy: f64) -> Result<(), String> {
        self.notify("NotifyPointerMotionRelative", &(dx, dy)).await
    }

    /// Absolute pointer position, in **stream pixels** — the same coordinate space as the video
    /// frames the peer is looking at, so a tap maps to the pixel that was tapped.
    pub async fn pointer_absolute(&self, x: f64, y: f64) -> Result<(), String> {
        // Resolved per attempt, not once: a reopen replaces the stream along with the session.
        self.dispatch("NotifyPointerMotionAbsolute", |live| {
            let stream = live.stream.clone().ok_or(
                "absolute pointer positioning needs a screencast-associated session, and this \
                 one is relative-only. Relative motion, buttons, scroll and keys all work.",
            )?;
            Ok((stream, x, y))
        })
        .await
    }

    pub async fn button(&self, button: i32, pressed: bool) -> Result<(), String> {
        self.notify("NotifyPointerButton", &(button, pressed)).await
    }

    /// One notch of scroll. `axis` 0 = vertical, 1 = horizontal.
    pub async fn scroll(&self, axis: u32, steps: i32) -> Result<(), String> {
        self.notify("NotifyPointerAxisDiscrete", &(axis, steps)).await
    }

    pub async fn touch_down(&self, slot: u32, x: f64, y: f64) -> Result<(), String> {
        self.dispatch("NotifyTouchDown", |live| {
            let stream =
                live.stream.clone().ok_or("touch needs a screencast-associated session")?;
            Ok((stream, slot, x, y))
        })
        .await
    }

    pub async fn touch_motion(&self, slot: u32, x: f64, y: f64) -> Result<(), String> {
        self.dispatch("NotifyTouchMotion", |live| {
            let stream =
                live.stream.clone().ok_or("touch needs a screencast-associated session")?;
            Ok((stream, slot, x, y))
        })
        .await
    }

    pub async fn touch_up(&self, slot: u32) -> Result<(), String> {
        self.notify("NotifyTouchUp", &(slot,)).await
    }

    /// Stop the session, and with it any ScreenCast session associated with it.
    ///
    /// One call, deliberately. An earlier version stopped the associated ScreenCast session first
    /// and the RemoteDesktop session second, on the theory that the child had to go before the
    /// parent; Mutter refuses the first call outright with `Must be stopped from remote desktop
    /// session`, so it only ever looked like it worked because the error was discarded. Stopping
    /// the RemoteDesktop session takes the ScreenCast session and its stream with it — verified by
    /// watching the objects disappear from `busctl --user tree org.gnome.Mutter.ScreenCast`.
    pub async fn stop(&self) {
        let session = self.live.read().await.session.clone();
        if let Ok(p) = zbus::Proxy::new(&self.conn, RD, session, RD_SESSION).await {
            let _ = p.call::<_, _, ()>("Stop", &()).await;
        }
        tracing::info!(bound = ?self.bound, "virtual input session stopped");
    }

    /// What this session is — and, asked rather than remembered, whether the compositor still has
    /// it.
    ///
    /// Async and one round trip more expensive than it was, on purpose. `enabled`, `bound` and
    /// `dropped_events` are all this process's own bookkeeping, and after a reap they were all
    /// still perfectly true and all beside the point: the reported state was
    /// `enabled: true, bound: relative, dropped_events: 0` while every event was failing with
    /// `UnknownMethod`. A status that cannot be wrong about the one thing that was wrong is worth a
    /// millisecond.
    pub async fn status(&self) -> serde_json::Value {
        let live = self.liveness().await;
        serde_json::json!({
            "enabled": self.is_enabled(),
            "absolute_available": self.has_absolute(),
            // Verified just now. `enabled` above is consent, which is a different question and was
            // the one being answered when someone asked whether input worked.
            "session_live": live.is_ok(),
            "session": match &live {
                Ok(()) => "live".to_string(),
                Err(why) => format!(
                    "{why} — the compositor destroyed it, which is what blanking or locking the \
                     screen does. The next injected event reopens it; there is nothing to turn off \
                     and on."
                ),
            },
            "session_reopens": self.reopens(),
            // Reported because it is not a setting any more — `rebind` moves it as captures come
            // and go, so "absolute is off" is an answer about right now, not about the opt-in.
            "bound": match &self.bound {
                Bound::Relative => "relative".to_string(),
                Bound::Monitor(m) => m.clone(),
                Bound::Virtual => "virtual".to_string(),
            },
            "dropped_events": self.dropped_events(),
            "rate_limit_per_sec": MAX_EVENTS_PER_SEC,
            "keyboard": "keysyms — keycodes are asymmetric with physical keys because keyd \
                         remaps below the compositor and injection happens above it",
            "reason": if self.is_enabled() {
                serde_json::Value::Null
            } else {
                serde_json::json!(
                    "off by default: this is remote control of the desktop, not a data feature"
                )
            },
        })
    }
}

/// Move the live session's ScreenCast association to `want`, reopening it if it does not match.
///
/// This is how absolute positioning comes and goes with a capture instead of being a permanent
/// setting. The association cannot be added to or removed from a running RemoteDesktop session —
/// see traps 1 and 3 in the module note, which between them mean the ScreenCast session must exist
/// before `Start` and can only be released by stopping the whole session — so "rebind" really is
/// "open a replacement and stop the old one".
///
/// Three things this deliberately does *not* do:
///
/// * **It does not enable input.** The consent flag is carried across untouched, so a rebind can
///   never turn remote control on for a desktop whose owner did not ask for it.
/// * **It does nothing when input has never been enabled.** No session means no association and no
///   indicator, so there is nothing to follow the capture with.
/// * **It does not tear the old session down before the new one is installed.** An event arriving
///   in the gap would otherwise be refused as "virtual input is switched off", which is a lie. The
///   remaining window is an event that already holds the old `Arc` and reaches a session that has
///   just stopped; that fails with a D-Bus error the caller reports, which is the smaller wrong.
///
/// ## The whole swap is under the write lock, including the D-Bus round trip
///
/// Not an oversight, and it is worth the ~50 ms an event might queue for. Ending one mirror calls
/// this twice — once from the phone's explicit stop and once from the bulk plane noticing the
/// socket close — and with the check, the open and the install as three separate steps both calls
/// opened a replacement session and the second install dropped the first on the floor. Measured on
/// the first End press: two `/org/gnome/Mutter/RemoteDesktop/Session` objects afterwards, one of
/// them owned by nothing, stoppable by nothing, and freed only by the daemon exiting.
pub async fn rebind(handle: &Handle, conn: &zbus::Connection, want: Bound) {
    let mut slot = handle.write().await;
    let Some(old) = slot.clone() else { return };
    if old.bound() == &want {
        return;
    }
    let opened = match &want {
        Bound::Relative => VirtualInput::open_relative_only(conn).await,
        Bound::Monitor(m) => VirtualInput::open(conn, Some(m.as_str())).await,
        Bound::Virtual => VirtualInput::open(conn, None).await,
    };
    match opened {
        Ok(new) => {
            new.set_enabled(old.is_enabled());
            *slot = Some(new);
            // Released before the old session is stopped: `stop` is another D-Bus round trip and
            // nothing waiting on the handle needs to be held up for it.
            drop(slot);
            old.stop().await;
            tracing::info!(from = ?old.bound(), to = ?want, "virtual input rebound");
        }
        // Left as it was rather than dropped. Losing absolute positioning degrades a mirror into
        // look-only; losing the session entirely would also take relative motion, the keyboard and
        // every notification reply with it, for a failure that has nothing to do with them.
        Err(e) => tracing::warn!(
            ?want,
            "could not rebind virtual input, keeping {:?}: {e}",
            old.bound()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{char_to_keysym, proves_nothing_ran};

    #[test]
    fn a_reaped_session_is_safe_to_resend_to() {
        // The exact reply from the reproduction: the shield went up, Mutter removed the session
        // object, and the bus answered for a path that is no longer there. An error reply is
        // generated *instead of* running the method, so nothing was injected.
        assert!(proves_nothing_ran("org.freedesktop.DBus.Error.UnknownMethod"));
        assert!(proves_nothing_ran("org.freedesktop.DBus.Error.UnknownObject"));
        // gnome-shell restarting takes every session with it, and takes the bus name too.
        assert!(proves_nothing_ran("org.freedesktop.DBus.Error.ServiceUnknown"));
    }

    #[test]
    fn an_ambiguous_failure_is_never_resent() {
        // These are the ones that would double a click. `Failed` is what Mutter itself answers, by
        // which point it may already have injected the event; a timeout or a dropped connection can
        // lose the *reply* to a call that ran perfectly well. Whether resending is safe is decided
        // by proof, not by whether the error looks similar.
        assert!(!proves_nothing_ran("org.freedesktop.DBus.Error.Failed"));
        assert!(!proves_nothing_ran("org.freedesktop.DBus.Error.NoReply"));
        assert!(!proves_nothing_ran("org.freedesktop.DBus.Error.Timeout"));
        assert!(!proves_nothing_ran("org.freedesktop.DBus.Error.AccessDenied"));
        assert!(!proves_nothing_ran("org.freedesktop.DBus.Error.Disconnected"));
    }

    #[test]
    fn ascii_maps_to_itself() {
        assert_eq!(char_to_keysym('a'), 0x61);
        assert_eq!(char_to_keysym('Z'), 0x5a);
        assert_eq!(char_to_keysym(' '), 0x20);
    }

    #[test]
    fn control_characters_use_dedicated_keysyms() {
        // The raw control codes do not work as keysyms; these three have named ones.
        assert_eq!(char_to_keysym('\n'), 0xff0d);
        assert_eq!(char_to_keysym('\t'), 0xff09);
        assert_eq!(char_to_keysym('\u{8}'), 0xff08);
    }

    #[test]
    fn beyond_latin1_uses_the_unicode_form() {
        // Notification replies are full of emoji, so this path is not hypothetical.
        assert_eq!(char_to_keysym('€'), 0x0100_20ac);
        // U+1F600 -> 0x01000000 + 0x1F600. Written out rather than computed, so the test
        // would fail if the formula changed rather than agreeing with itself.
        assert_eq!(char_to_keysym('😀'), 0x0101_F600);
    }
}
