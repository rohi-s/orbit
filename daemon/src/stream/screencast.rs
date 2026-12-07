//! Mutter ScreenCast — the capture half of T24.
//!
//! Two things are wanted from Mutter, and they are different features that happen to share an
//! interface:
//!
//! * **`RecordVirtual`** creates a *new* monitor that does not physically exist and streams it.
//!   That is phone-as-second-monitor: Mutter manages it as a real output, so windows can be
//!   moved onto it and the desktop treats it as another screen. Phase 0 proved this works,
//!   including at 720×1600, which is why `evdi` was never needed.
//! * **`RecordMonitor`** streams an existing screen. That is laptop→phone mirroring — the phone
//!   shows what `eDP-1` shows.
//!
//! ## The three things that will break this if forgotten
//!
//! 1. **Never put `framerate` in the consumer's caps.** It must stay variable (`0/1`).
//!    A fixed framerate makes the pipeline fail with `not-negotiated (-4)`, and the error names
//!    the wrong element. Paid for in Phase 0; the constraint lives in `pipeline.rs`.
//! 2. **Size is chosen by the consumer, not requested from Mutter.** `RecordVirtual` takes no
//!    dimensions. The virtual monitor becomes whatever resolution the PipeWire consumer
//!    negotiates, so the size belongs in the GStreamer caps immediately after `pipewiresrc`.
//! 3. **The session must outlive the stream.** Dropping the D-Bus session tears down the
//!    virtual monitor, and on a physical monitor it silently stops delivering buffers. Hence
//!    [`Session`] holds the proxy for its whole life and stops explicitly.
//!
//! ## Display scale
//!
//! This panel is scaled **1.25**. `RecordArea` coordinates are logical pixels while buffers
//! arrive in device pixels, so a 1920×40 request yields 2400×50 — correct, not a bug. It bit
//! the screenshot helper once. `RecordVirtual` sidesteps it entirely, since a virtual monitor
//! has no physical scale of its own.

use std::collections::HashMap;

use zbus::zvariant::{OwnedObjectPath, Value};

const DEST: &str = "org.gnome.Mutter.ScreenCast";
const PATH: &str = "/org/gnome/Mutter/ScreenCast";
const IFACE: &str = "org.gnome.Mutter.ScreenCast";
const SESSION_IFACE: &str = "org.gnome.Mutter.ScreenCast.Session";
const STREAM_IFACE: &str = "org.gnome.Mutter.ScreenCast.Stream";

/// How the cursor should appear in the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorMode {
    /// Not in the stream at all.
    Hidden = 0,
    /// Composited into the frames. What mirroring wants — the phone has no pointer of its own
    /// to draw, so a cursor that is not in the pixels is a cursor nobody can see.
    Embedded = 1,
    /// Delivered as separate metadata. Needs a consumer that reads it; `pipewiresrc` into a
    /// plain encoder does not, so this would silently lose the cursor.
    Metadata = 2,
}

/// What to capture.
#[derive(Debug, Clone)]
pub enum Target {
    /// A new virtual monitor. Phone-as-second-monitor.
    Virtual,
    /// An existing output, by connector name (e.g. `eDP-1`). Now only a fallback: laptop→phone
    /// mirroring moved to [`Target::Area`] on 2026-09-30 for the reason below.
    ///
    /// **Do not use this for anything that must keep receiving frames while a fullscreen window is
    /// on screen.** See [`Target::Area`].
    Monitor(String),
    /// A rectangle of the stage in **logical** coordinates. Screen-following bias lighting.
    ///
    /// ## Why bias lighting records an area rather than the monitor it covers
    ///
    /// `RecordMonitor` stops delivering buffers entirely while an unredirected fullscreen window
    /// owns the output — Mutter hands that surface straight to the display controller and there is
    /// no composited stage left to copy from. Measured on this machine, 25 Aug 2026, capturing
    /// HDMI-1 (1920x1080) with a looping 60 fps video:
    ///
    /// | capture | windowed | fullscreen |
    /// |---|---|---|
    /// | `RecordMonitor` | 39.2 fps | **0.0 fps** |
    /// | `RecordArea` over the same rectangle | — | **39.0 fps** |
    ///
    /// Not a slow trickle: *zero* frames in ten seconds, and the transition is instant in both
    /// directions — a mid-capture fullscreen toggle showed 40 fps, a 6.7 s gap, then 40 fps again.
    /// `cursor-mode` makes no difference (0, 1 and 2 all deliver nothing). Raising any window above
    /// the fullscreen one brings the frames straight back, which is what identifies the cause as
    /// unredirection rather than anything about the stream.
    ///
    /// **The portal route is not a way out, and that is worth knowing because it is the obvious next
    /// idea.** `org.freedesktop.portal.ScreenCast` is what HyperHDR uses — verified by
    /// `strings /usr/lib64/hyperhdr/libsmart-pipewire.so`, which names the portal interfaces and no
    /// Mutter one — and `xdg-desktop-portal-gnome` implements a monitor source by calling this same
    /// `RecordMonitor`. Driven directly with HyperHDR's own stored restore token, the portal path
    /// also delivered **0 frames in 10 s** against a fullscreen video. So HyperHDR does not work in
    /// fullscreen on this machine either; `RecordArea` is not a way of catching up with it but a way
    /// past it.
    ///
    /// The coordinates are logical pixels, the same space `RecordArea` uses everywhere — see the
    /// display-scale note at the top of this module.
    Area { x: i32, y: i32, width: i32, height: i32 },
}

/// A live ScreenCast session. Stops on drop, and also has an explicit [`Session::stop`].
pub struct Session {
    conn: zbus::Connection,
    session_path: OwnedObjectPath,
    pub node_id: u32,
    pub target: Target,
}

impl Session {
    /// Open a session, start it, and wait for the PipeWire node id.
    ///
    /// The signal subscription is established **before** `Start` is called. Mutter emits
    /// `PipeWireStreamAdded` as part of starting, so subscribing afterwards is a race that
    /// loses roughly whenever the machine is busy — and it fails as a timeout, which reads
    /// like Mutter not answering rather than like a missed signal.
    pub async fn open(
        conn: &zbus::Connection,
        target: Target,
        cursor: CursorMode,
    ) -> anyhow::Result<Self> {
        let sc = zbus::Proxy::new(conn, DEST, PATH, IFACE).await?;
        let opts: HashMap<&str, Value> = HashMap::new();
        let session_path: OwnedObjectPath = sc.call("CreateSession", &(opts,)).await?;

        // From here on a session exists on Mutter's side, and every way out of this function has
        // to stop it. The record-and-start half is therefore a separate call whose error is
        // handled rather than a run of `?` — which is what it used to be, and which leaked the
        // session on every failure. Reproduced by asking for a mirror while the laptop panel was
        // asleep: `RecordMonitor` answers `Failed to record monitor: Monitor not active`, and
        // `/org/gnome/Mutter/ScreenCast/Session/u42` was still on the bus afterwards, owned by
        // nothing and stoppable by nothing until the daemon exited.
        let node_id = match Self::record_and_start(conn, &session_path, &target, cursor).await {
            Ok(id) => id,
            Err(e) => {
                if let Ok(p) =
                    zbus::Proxy::new(conn, DEST, session_path.clone(), SESSION_IFACE).await
                {
                    let _ = p.call::<_, _, ()>("Stop", &()).await;
                }
                return Err(e);
            }
        };

        // Let the node settle before anyone tries to consume it.
        //
        // Mutter emits PipeWireStreamAdded as soon as the node exists, which is *before* it is
        // ready to have an output format set on it. A consumer that connects immediately gets
        // `error set output format: -22 (Invalid argument)` from pipewiresrc, or for a physical
        // monitor an `Internal data stream error` — neither of which mentions timing.
        //
        // Reproduced repeatedly: every manual test that worked had several seconds between the
        // signal and starting GStreamer, and every daemon attempt that failed had milliseconds.
        // For a virtual monitor there is real work in between, because Mutter has to construct
        // a MetaVirtualMonitor and let the rest of the desktop notice a new output.
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;

        tracing::info!(?target, node_id, "screencast started");
        Ok(Self {
            conn: conn.clone(),
            session_path,
            node_id,
            target,
        })
    }

    /// Pick the target, subscribe, start, and return the PipeWire node id.
    ///
    /// Split out of [`Session::open`] purely so that a failure anywhere in here is a single
    /// `Err` the caller can stop the session on. Nothing in it cleans up after itself, on
    /// purpose: two places both trying to stop the same session is how one of them ends up
    /// stopping a session that a retry has already replaced.
    async fn record_and_start(
        conn: &zbus::Connection,
        session_path: &OwnedObjectPath,
        target: &Target,
        cursor: CursorMode,
    ) -> anyhow::Result<u32> {
        let session = zbus::Proxy::new(conn, DEST, session_path.clone(), SESSION_IFACE).await?;

        let mut props: HashMap<&str, Value> = HashMap::new();
        props.insert("cursor-mode", Value::U32(cursor as u32));

        let stream_path: OwnedObjectPath = match target {
            Target::Virtual => session.call("RecordVirtual", &(props,)).await?,
            Target::Monitor(connector) => {
                session.call("RecordMonitor", &(connector.as_str(), props)).await?
            }
            Target::Area { x, y, width, height } => {
                session.call("RecordArea", &(*x, *y, *width, *height, props)).await?
            }
        };

        let stream = zbus::Proxy::new(conn, DEST, stream_path, STREAM_IFACE).await?;
        let mut added = stream.receive_signal("PipeWireStreamAdded").await?;

        session.call::<_, _, ()>("Start", &()).await?;

        // 10s is generous. Mutter answers in milliseconds when it is going to answer at all;
        // a timeout here means the stream was refused rather than delayed.
        match tokio::time::timeout(
            std::time::Duration::from_secs(10),
            futures_util::StreamExt::next(&mut added),
        )
        .await
        {
            Ok(Some(msg)) => Ok(msg.body().deserialize()?),
            Ok(None) => {
                anyhow::bail!("Mutter closed the stream signal without sending a node id")
            }
            Err(_) => anyhow::bail!(
                "Mutter did not emit PipeWireStreamAdded within 10s for {target:?}. \
                 For a monitor target, check the connector name against \
                 `orbitctl caps` — a wrong name is accepted by RecordMonitor and then \
                 never produces a stream."
            ),
        }
    }

    pub async fn stop(&self) {
        if let Ok(p) =
            zbus::Proxy::new(&self.conn, DEST, self.session_path.clone(), SESSION_IFACE).await
        {
            let _ = p.call::<_, _, ()>("Stop", &()).await;
            tracing::info!(node_id = self.node_id, "screencast stopped");
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Best effort. A leaked session leaves a phantom monitor that the desktop keeps
        // arranging windows onto, with no visible owner — considerably more annoying than a
        // stream that ends. Spawned because Drop cannot await.
        let conn = self.conn.clone();
        let path = self.session_path.clone();
        let node = self.node_id;
        tokio::spawn(async move {
            if let Ok(p) = zbus::Proxy::new(&conn, DEST, path, SESSION_IFACE).await {
                let _ = p.call::<_, _, ()>("Stop", &()).await;
                tracing::debug!(node_id = node, "screencast session stopped on drop");
            }
        });
    }
}

// NOTE: there is deliberately no `monitors()` here.
//
// A first version queried `org.gnome.Mutter.DisplayConfig.GetCurrentState` to list connector
// names. That duplicated work the capability manifest already does — `LaptopManifest.monitors`
// is populated at startup from the same source — and it fought zvariant's lifetimes for no
// benefit, because `GetCurrentState` returns deeply nested maps whose borrowed `Value` cannot
// satisfy a `'static` bound.
//
// Callers take the connector name from the manifest instead. One prober, one answer.
