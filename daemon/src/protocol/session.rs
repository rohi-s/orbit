//! A live peer connection.
//!
//! Until now the handshake exchanged identities and hung up. Everything real —
//! battery, clipboard, notifications, media — needs the connection to *stay* open, so
//! this owns that: a read loop that dispatches inbound packets, and a channel for
//! outbound ones.
//!
//! Design constraint from §3.4: the phone's foreground service will be killed, so a
//! session ending is the normal case, not an error. Reconnection must be cheap and
//! idempotent, and nothing may assume a session outlives a single use.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Notify, RwLock};
use tracing::{debug, info, warn};

use super::{Identity, Packet};

/// Outbound queue depth. Small on purpose: if we are this far behind, dropping and
/// letting the peer resync beats buffering unbounded memory on a laptop that is
/// already swapping (RECON RISK 7).
const OUTBOX: usize = 64;

/// How long a session may go without a single byte from the peer before it is torn down.
///
/// A dead TCP connection does not announce itself. If the peer's host vanishes — laptop suspended,
/// phone's process killed, cable pulled — no FIN and no RST ever arrive, so `read_line` blocks
/// forever and the session looks perfectly healthy. Measured on this project: the daemon logged a
/// session open at 11:08 and did not log its close until 12:27, holding a corpse for **78 minutes**
/// while everything addressed to that device went into a socket nobody would ever read.
pub const SILENCE_LIMIT: Duration = Duration::from_secs(45);

/// How long to wait before poking a quiet peer.
///
/// Only a *quiet* one: if packets are flowing there is nothing to establish and no probe is sent, so
/// an active link pays nothing for this. A Ping and its Pong are a few dozen bytes, and the peer
/// answers Ping in the read loop below regardless of plugin state.
pub const PROBE_AFTER: Duration = Duration::from_secs(15);

/// Milliseconds since this process started, on the *monotonic* clock.
///
/// Deliberately not `SystemTime`. The watchdog below sleeps on `tokio::time`, which is monotonic, and
/// compared the result against a wall-clock difference — so an NTP correction or a manual clock change
/// either killed a perfectly healthy link (clock jumped forward: the link looks silent for hours) or kept
/// a dead one alive indefinitely (clock jumped back). This laptop resyncs its clock on resume from
/// suspend, which is exactly when the link needs judging correctly.
fn now_ms() -> u64 {
    /// Fixed at first use; `Instant` has no epoch of its own.
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

pub struct Session {
    pub peer: Identity,
    pub fingerprint: String,
    tx: mpsc::Sender<Packet>,
    /// Unix ms of the last packet *received*. The only trustworthy evidence the peer is still there:
    /// a successful write proves nothing, because the kernel accepts bytes into the send buffer of a
    /// connection whose far end is long gone.
    last_rx: Arc<AtomicU64>,
    /// Tears the session down from outside the read loop.
    ///
    /// `notify_one` rather than `notify_waiters` on purpose: it stores a permit, so a kill issued
    /// before the read loop reaches its `select!` still takes effect. With `notify_waiters` that
    /// signal would be dropped and the session would survive its own eviction.
    kill: Arc<Notify>,
}

/// How long a send may wait for outbox space before it is treated as a peer too far behind.
///
/// `tx.send().await` on its own waits for ever when the outbox is full, which it is whenever the peer's
/// receive window has closed. That parked the caller indefinitely, and because the read loop only notices
/// a kill at its `select!`, a loop parked in `send` could not be torn down at all — the watchdog's
/// `close()` did nothing and the socket, tasks and map entry leaked for the life of the process. It also
/// head-of-line blocked `broadcast`, so one stuck peer froze clipboard and notification sync for everyone.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

impl Session {
    /// Queue a packet. Returns false if the peer is gone or too far behind — callers
    /// should treat that as "not connected", never as fatal.
    pub async fn send(&self, p: Packet) -> bool {
        match tokio::time::timeout(SEND_TIMEOUT, self.tx.send(p)).await {
            Ok(r) => r.is_ok(),
            Err(_) => {
                // Bounded rather than infinite. A peer that cannot absorb 64 queued packets in ten
                // seconds is not keeping up, which is the documented meaning of `false` here.
                tracing::warn!("outbox still full after {}s; treating the peer as too far behind",
                               SEND_TIMEOUT.as_secs());
                false
            }
        }
    }

    pub fn try_send(&self, p: Packet) -> bool {
        self.tx.try_send(p).is_ok()
    }

    /// Record that something arrived from the peer.
    pub fn touch(&self) {
        self.last_rx.store(now_ms(), Ordering::Relaxed);
    }

    /// How long since anything was received.
    pub fn silent_for(&self) -> Duration {
        Duration::from_millis(now_ms().saturating_sub(self.last_rx.load(Ordering::Relaxed)))
    }

    /// Ask the read loop to end, which closes the socket and removes the session.
    pub fn close(&self) {
        self.kill.notify_one();
    }

    /// A session with no socket behind it, for tests in other modules.
    ///
    /// Returns the outbox receiver, so a test can read the packet a plugin sent and then feed a
    /// reply back through that plugin's `on_packet` — which is the same path a real reply takes.
    /// Without this, anything that talks to the phone can only be tested in its "nobody is
    /// connected" state, and the interesting cases are all on the other side of that.
    #[cfg(test)]
    pub fn fake(id: &str, name: &str) -> (Arc<Self>, mpsc::Receiver<Packet>) {
        let (tx, rx) = mpsc::channel(OUTBOX);
        let s = Arc::new(Self {
            peer: super::Identity {
                device_id: id.to_string(),
                device_name: name.to_string(),
                device_type: super::DeviceType::Phone,
                protocol_version: 1,
                tcp_port: 5290,
                capabilities: serde_json::Value::Null,
                plugins: Vec::new(),
                addresses: Vec::new(),
            },
            fingerprint: "aa:bb".into(),
            tx,
            last_rx: Arc::new(AtomicU64::new(now_ms())),
            kill: Arc::new(Notify::new()),
        });
        (s, rx)
    }
}

/// Every currently connected peer, keyed by device id.
#[derive(Default)]
pub struct Sessions {
    inner: RwLock<std::collections::HashMap<String, Arc<Session>>>,
}

impl Sessions {
    /// Register a session, replacing any earlier one for the same device.
    ///
    /// The old session is **closed**, not merely dropped from the map. Overwriting the entry used to
    /// leave the previous connection's read loop blocked forever and its writer task alive, so every
    /// reconnect leaked a socket: three established connections to one phone were observed, two of
    /// them corpses. A device has one link at a time by definition, so the earlier one is wrong.
    pub async fn insert(&self, s: Arc<Session>) {
        let previous = self
            .inner
            .write()
            .await
            .insert(s.peer.device_id.clone(), s.clone());
        if let Some(old) = previous {
            tracing::info!(
                device = %old.peer.device_name,
                "superseded by a new connection; closing the old session"
            );
            old.close();
        }
    }

    pub async fn remove(&self, device_id: &str) {
        self.inner.write().await.remove(device_id);
    }

    /// Remove a device's session **only if** it is still this exact one.
    ///
    /// One critical section, deliberately. The previous version read the map, awaited, then removed —
    /// so a replacement inserted in that window was deleted by its own predecessor on the way out. The
    /// result was the worst possible state: a live socket with a live read loop, writer and watchdog, and
    /// no entry in the map, so every send reported "not connected" and the watchdog never fired because
    /// the peer was talking normally. It could not self-heal.
    pub async fn remove_if_current(&self, device_id: &str, session: &Arc<Session>) -> bool {
        let mut map = self.inner.write().await;
        match map.get(device_id) {
            Some(cur) if Arc::ptr_eq(cur, session) => {
                map.remove(device_id);
                true
            }
            _ => false,
        }
    }

    pub async fn get(&self, device_id: &str) -> Option<Arc<Session>> {
        self.inner.read().await.get(device_id).cloned()
    }

    pub async fn list(&self) -> Vec<Arc<Session>> {
        self.inner.read().await.values().cloned().collect()
    }

    /// Close every session, so each peer has to reconnect. Returns how many were closed.
    ///
    /// Called on resume from suspend. A TCP session that died while the laptop slept is
    /// indistinguishable from a live one from in here: the socket is still open as far as this
    /// process is concerned, so `broadcast` counts it and returns 1, and the caller then waits out
    /// its entire timeout for a reply that cannot arrive. The kernel will eventually notice, but
    /// "eventually" is minutes of retransmits.
    ///
    /// That is precisely how a remote unlock failed after a long sleep. Measured, from the journal:
    ///
    /// ```text
    /// 13:29:52  PM: suspend exit
    /// 13:29:54  relaying an unlock challenge to the phone
    /// 13:30:19  the unlock relay came back empty  outcome="timeout"
    /// ```
    ///
    /// against the same request on a live link taking six seconds. Wake-on-LAN kept working
    /// throughout, which is what made it look like an unlock bug rather than a stale-socket one —
    /// waking needs no session at all.
    ///
    /// Closing is the honest move rather than probing: the peer reconnects in the ordinary way, and
    /// until it does `broadcast` returns 0 and callers get an immediate, accurate "nobody is
    /// connected" instead of a 25-second silence.
    pub async fn close_all(&self) -> usize {
        let all = self.list().await;
        for s in &all {
            s.close();
        }
        all.len()
    }

    pub async fn broadcast(&self, p: Packet) -> usize {
        let mut n = 0;
        for s in self.list().await {
            if s.send(p.clone()).await {
                n += 1;
            }
        }
        n
    }

    /// Broadcast to everyone *except* one device.
    ///
    /// This is how a synced clipboard avoids a loop. The naive version — ingest, then
    /// broadcast to all — sends the phone's own text straight back to it, and with two
    /// peers connected that ping-pongs. Receiver-side dedup masks it but does not stop
    /// the traffic, and traffic is exactly what §4 is trying to account for.
    pub async fn broadcast_except(&self, except: &str, p: Packet) -> usize {
        let mut n = 0;
        for s in self.list().await {
            if s.peer.device_id == except {
                continue;
            }
            if s.send(p.clone()).await {
                n += 1;
            }
        }
        n
    }

    /// Send to one peer. False means "not connected", never fatal (§3.4).
    pub async fn send_to(&self, device_id: &str, p: Packet) -> bool {
        match self.get(device_id).await {
            Some(s) => s.send(p).await,
            None => false,
        }
    }

    /// The peer we would address when the caller did not name one.
    ///
    /// There is exactly one phone in this setup, so "the connected peer" is almost
    /// always unambiguous. Returning the id rather than the session keeps callers from
    /// holding a session across an await point, which would pin a dead connection.
    pub async fn any_device_id(&self) -> Option<String> {
        self.inner.read().await.keys().next().cloned()
    }
}

/// What to do with an inbound packet. Returning a packet sends a reply.
///
/// **Async, and awaited in the read loop rather than spawned.** The first version
/// returned `Option<Packet>` synchronously and the caller spawned a task per packet,
/// which made arrival order arbitrary. That is invisible for battery and clipboard
/// updates and fatal for file transfer: chunks must be hashed in sequence, so a
/// reordered pair produces a file that is byte-correct on disk and fails its sha256 for
/// no discoverable reason.
///
/// Awaiting here also gives the right backpressure. A peer sending chunks faster than
/// we can write them should be slowed by TCP, not absorbed into unbounded task memory on
/// a laptop that already swaps (RECON RISK 7).
pub type DispatchFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Option<Packet>> + Send>>;
pub type Dispatch = Arc<dyn Fn(String, Packet) -> DispatchFuture + Send + Sync>;

/// Drive a connected TLS stream until it closes.
///
/// Generic over the stream so it works for both directions: we are the TLS server when
/// a peer connects after our announcement, and the client when we connect to theirs.
pub async fn run<S>(
    stream: S,
    peer: Identity,
    fingerprint: String,
    sessions: Arc<Sessions>,
    dispatch: Dispatch,
    our_device_id: &str,
) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let device_id = peer.device_id.clone();
    let device_name = peer.device_name.clone();

    // The loopback self-test connects to our own listener, which would otherwise
    // register a session against ourselves and show up as a phantom peer — the same
    // class of bug as the daemon discovering its own UDP broadcasts. Serve the
    // handshake, then hang up rather than tracking it.
    if device_id == our_device_id {
        debug!("loopback self-test connection; not tracking as a session");
        return Ok(());
    }
    let (tx, mut rx) = mpsc::channel::<Packet>(OUTBOX);

    let session = Arc::new(Session {
        peer,
        fingerprint,
        tx,
        // Starts now, not at zero: a session is not silent the instant it is created.
        last_rx: Arc::new(AtomicU64::new(now_ms())),
        kill: Arc::new(Notify::new()),
    });
    let kill = session.kill.clone();
    sessions.insert(session.clone()).await;
    info!(device = %device_name, "session open");

    // Liveness watchdog.
    //
    // Separate task rather than a timeout around the read, because `read_line` is not
    // cancellation-safe: dropping it mid-line can lose buffered bytes. Here cancellation only ever
    // happens when the session is being torn down anyway, where losing a partial line is irrelevant.
    let watchdog = {
        let session = session.clone();
        let name = device_name.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(PROBE_AFTER).await;
                let quiet = session.silent_for();
                if quiet >= SILENCE_LIMIT {
                    warn!(
                        device = %name,
                        silent_secs = quiet.as_secs(),
                        "no reply from the peer; closing what is left of the session"
                    );
                    session.close();
                    return;
                }
                if quiet >= PROBE_AFTER {
                    // Nonce is only echoed back, so a counter would add state for nothing; the
                    // arrival of *any* packet is what refreshes liveness.
                    if !session.try_send(Packet::Ping { nonce: now_ms() }) {
                        debug!(device = %name, "outbox full; skipping this probe");
                    }
                }
            }
        })
    };

    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);

    // Writer task. Kept separate so a slow peer cannot block packet dispatch.
    let writer = tokio::spawn(async move {
        while let Some(p) = rx.recv().await {
            let line = match p.to_line() {
                Ok(l) => l,
                Err(e) => {
                    warn!("undeliverable packet: {e}");
                    continue;
                }
            };
            if write_half.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if write_half.flush().await.is_err() {
                break;
            }
        }
    });

    // Read loop.
    let mut line = String::new();
    loop {
        line.clear();
        let n = tokio::select! {
            biased;
            // Checked first so a kill issued while data is also pending still wins: once a session
            // has been superseded or declared dead, processing one more packet from it is wrong.
            _ = kill.notified() => {
                debug!(device = %device_name, "session closed on request");
                break;
            }
            r = reader.read_line(&mut line) => match r {
                Ok(n) => n,
                Err(e) => {
                    debug!(device = %device_name, "read error: {e}");
                    break;
                }
            },
        };
        if n == 0 {
            debug!(device = %device_name, "peer closed");
            break;
        }
        // Anything at all, decodable or not, proves the peer is alive.
        session.touch();

        let pkt = match Packet::from_line(&line) {
            Ok(p) => p,
            Err(e) => {
                // Unknown packet types are ignored deliberately: it is what lets the
                // two halves ship independently (§1.3).
                debug!(device = %device_name, "undecodable packet: {e}");
                continue;
            }
        };

        // Ping/Pong is handled here rather than in a plugin: it measures the *app* path
        // and must answer even if every plugin is unavailable.
        let reply = match &pkt {
            Packet::Ping { nonce } => Some(Packet::Pong { nonce: *nonce }),
            _ => dispatch(device_id.clone(), pkt).await,
        };
        if let Some(r) = reply {
            if !session.send(r).await {
                break;
            }
        }
    }

    watchdog.abort();
    // Only if this session is still the registered one. A superseded session must not evict its
    // replacement from the map on its way out — that would leave the device with a live socket and no
    // session, which is the same silent hole this whole change exists to close.
    let still_current = sessions.remove_if_current(&device_id, &session).await;
    writer.abort();
    info!(device = %device_name, superseded = !still_current, "session closed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::DeviceType;

    fn session_for(id: &str) -> (Arc<Session>, mpsc::Receiver<Packet>) {
        let (tx, rx) = mpsc::channel(OUTBOX);
        let s = Arc::new(Session {
            peer: Identity {
                device_id: id.to_string(),
                device_name: format!("device-{id}"),
                device_type: DeviceType::Phone,
                protocol_version: 1,
                tcp_port: 5290,
                capabilities: serde_json::Value::Null,
                plugins: Vec::new(),
                addresses: Vec::new(),
            },
            fingerprint: "aa:bb".into(),
            tx,
            last_rx: Arc::new(AtomicU64::new(now_ms())),
            kill: Arc::new(Notify::new()),
        });
        (s, rx)
    }

    #[tokio::test]
    async fn removing_a_superseded_session_does_not_evict_its_replacement() {
        // The exact interleaving that used to lose the link: A decides it is current, B replaces it, then
        // A removes — deleting B and leaving a live socket with no session.
        let sessions = Sessions::default();
        let (a, _ra) = session_for("dev");
        let (b, _rb) = session_for("dev");
        sessions.insert(a.clone()).await;
        sessions.insert(b.clone()).await;

        // A now tears down and tries to remove itself.
        assert!(
            !sessions.remove_if_current("dev", &a).await,
            "A must not remove anything: it is no longer the registered session"
        );
        let current = sessions.get("dev").await.expect("B must still be registered");
        assert!(Arc::ptr_eq(&current, &b));

        // And B removing itself does work.
        assert!(sessions.remove_if_current("dev", &b).await);
        assert!(sessions.get("dev").await.is_none());
    }

    #[tokio::test]
    async fn a_send_to_a_full_outbox_gives_up_rather_than_parking_for_ever() {
        // With the receiver alive but never reading, the channel fills and `send` used to wait
        // indefinitely — which made the session unkillable and blocked every broadcaster behind it.
        let (s, _rx) = session_for("dev");
        for _ in 0..OUTBOX {
            assert!(s.try_send(Packet::Ping { nonce: 1 }), "filling the outbox");
        }
        assert!(!s.try_send(Packet::Ping { nonce: 2 }), "outbox should now be full");

        let started = std::time::Instant::now();
        let ok = tokio::time::timeout(SEND_TIMEOUT + Duration::from_secs(5), s.send(Packet::Ping { nonce: 3 })).await;
        assert!(ok.is_ok(), "send() never returned — it is still parking for ever");
        assert!(!ok.unwrap(), "a full outbox must report the peer as too far behind");
        assert!(started.elapsed() >= SEND_TIMEOUT, "returned before the timeout could have elapsed");
    }

    #[tokio::test]
    async fn a_fresh_session_is_not_silent() {
        let (s, _rx) = session_for("a");
        assert!(
            s.silent_for() < Duration::from_secs(1),
            "a session must not look dead the moment it is created, or the watchdog kills it on sight"
        );
    }

    #[tokio::test]
    async fn touch_resets_the_silence_clock() {
        let (s, _rx) = session_for("a");
        // Backdate past the limit, as a genuinely dead peer would.
        // Saturating, because `now_ms` is monotonic-from-start and is a small number early in a test run.
        s.last_rx.store(0, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(s.silent_for() >= Duration::from_millis(1));
        // The real check: the liveness clock must not be the wall clock, or a resume-from-suspend NTP
        // correction decides whether the link lives.
        let a = now_ms();
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(now_ms() >= a + 4, "the liveness clock did not advance monotonically");
        s.touch();
        assert!(s.silent_for() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn close_is_not_lost_when_issued_before_the_reader_waits() {
        // The reason `notify_one` is used instead of `notify_waiters`. A kill sent while the read loop
        // is busy — exactly when a session is superseded — must still be delivered.
        let (s, _rx) = session_for("a");
        s.close();
        let woke = tokio::time::timeout(Duration::from_millis(50), s.kill.notified()).await;
        assert!(woke.is_ok(), "the kill signal was dropped, so the session would have survived it");
    }

    #[tokio::test]
    async fn inserting_a_second_session_for_one_device_closes_the_first() {
        let sessions = Sessions::default();
        let (first, _rx1) = session_for("same-device");
        let (second, _rx2) = session_for("same-device");
        sessions.insert(first.clone()).await;
        sessions.insert(second.clone()).await;

        // Exactly one session, and it is the newer one.
        assert_eq!(sessions.list().await.len(), 1);
        let current = sessions.get("same-device").await.unwrap();
        assert!(Arc::ptr_eq(&current, &second));

        // And the displaced one was told to go, rather than left with a live socket nobody reads.
        let woke = tokio::time::timeout(Duration::from_millis(50), first.kill.notified()).await;
        assert!(woke.is_ok(), "the superseded session was dropped from the map but never closed");
    }

    #[tokio::test]
    async fn two_devices_keep_their_own_sessions() {
        let sessions = Sessions::default();
        let (a, _ra) = session_for("a");
        let (b, _rb) = session_for("b");
        sessions.insert(a.clone()).await;
        sessions.insert(b.clone()).await;
        assert_eq!(sessions.list().await.len(), 2);
        // Neither was closed: replacing is per-device, not global.
        assert!(tokio::time::timeout(Duration::from_millis(30), a.kill.notified()).await.is_err());
    }
}
