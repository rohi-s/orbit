//! Proximity lock — T18, PROJECT_PLAN §6.
//!
//! Lock the laptop when the phone leaves.
//!
//! ## Why this is off by default and stays off until asked
//!
//! Every other feature in this project fails softly: a clipboard that does not sync is an
//! annoyance. This one fails by **locking a machine someone is using**, which interrupts
//! work and, done twice, gets the feature switched off forever. So the defaults are chosen
//! for the false-positive case rather than the happy path, and the guards below exist
//! because each of them corresponds to a way the phone can appear to leave without leaving:
//!
//! * **Never lock unless the phone has actually been seen this run.** Otherwise a laptop
//!   that boots without the phone nearby locks immediately and repeatedly.
//! * **A grace period, not an instant trigger.** The phone's foreground service is killed
//!   routinely (§3.4) and reconnects within seconds. Treating that as departure would lock
//!   the laptop while its owner is sitting in front of it.
//! * **Respect an idle inhibitor.** `caffeine@patapon.info` is installed. When something
//!   holds an idle inhibit, the user has explicitly said "do not blank this screen" —
//!   overriding that from a proximity heuristic is exactly the wrong call, so we skip and
//!   log instead.
//! * **Lock once per departure.** Re-issuing a lock every tick while the phone is away
//!   spams the journal and would fight anyone who unlocked deliberately.
//!
//! The last guard is the important one conceptually: the phone being away is not a
//! continuous command to lock. It is an event, and events fire once.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::protocol::session::Sessions;

/// How long the phone must be continuously absent before we act.
const DEFAULT_GRACE_SECS: u64 = 90;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProximityStatus {
    pub enabled: bool,
    pub grace_secs: u64,
    /// Has the phone connected at all since the daemon started? Locking is inhibited until
    /// this is true.
    pub armed: bool,
    pub phone_present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub away_for_secs: Option<u64>,
    pub locked_this_departure: bool,
    /// Why nothing is happening, when nothing is happening. Always populated when the
    /// feature is on but idle, so "it did not lock" is never a mystery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub struct Proximity {
    enabled: AtomicBool,
    grace_secs: AtomicU64,
    /// Set the first time a phone connects. Never cleared — see the guards above.
    armed: AtomicBool,
    /// Unix seconds the phone was last seen connected. 0 = never.
    last_seen: AtomicU64,
    locked_this_departure: AtomicBool,
    sessions: Arc<Sessions>,
    conn: zbus::Connection,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Proximity {
    pub fn new(sessions: Arc<Sessions>, conn: zbus::Connection) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(false),
            grace_secs: AtomicU64::new(DEFAULT_GRACE_SECS),
            armed: AtomicBool::new(false),
            last_seen: AtomicU64::new(0),
            locked_this_departure: AtomicBool::new(false),
            sessions,
            conn,
        })
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        if on {
            // Re-arming on enable rather than trusting an old observation: whatever was
            // true before the user switched this on is not evidence about now.
            self.locked_this_departure.store(false, Ordering::Relaxed);
            tracing::info!(
                grace = self.grace_secs.load(Ordering::Relaxed),
                "proximity lock enabled"
            );
        } else {
            tracing::info!("proximity lock disabled");
        }
    }

    pub fn set_grace(&self, secs: u64) {
        // Floor of 30s. Anything shorter is inside the window where the phone's service is
        // routinely killed and restarted, which would make false locks the common case.
        self.grace_secs.store(secs.max(30), Ordering::Relaxed);
    }

    /// Is anything holding an idle inhibit? `caffeine` does exactly this.
    ///
    /// Flag 8 is `INHIBIT_IDLE` in `org.gnome.SessionManager`. An error here is treated as
    /// "not inhibited": failing to read the inhibitor should not silently disable a feature
    /// the user switched on, and the grace period already makes a spurious lock unlikely.
    async fn idle_inhibited(&self) -> bool {
        let proxy = zbus::Proxy::new(
            &self.conn,
            "org.gnome.SessionManager",
            "/org/gnome/SessionManager",
            "org.gnome.SessionManager",
        )
        .await;
        match proxy {
            Ok(p) => p.call::<_, _, bool>("IsInhibited", &(8u32)).await.unwrap_or(false),
            Err(_) => false,
        }
    }

    async fn lock_session(&self) -> Result<(), String> {
        let proxy = zbus::Proxy::new(
            &self.conn,
            "org.gnome.ScreenSaver",
            "/org/gnome/ScreenSaver",
            "org.gnome.ScreenSaver",
        )
        .await
        .map_err(|e| format!("cannot reach org.gnome.ScreenSaver: {e}"))?;
        proxy
            .call::<_, _, ()>("Lock", &())
            .await
            .map_err(|e| format!("Lock failed: {e}"))
    }

    /// One evaluation. Called on a timer.
    pub async fn tick(&self) {
        let present = !self.sessions.list().await.is_empty();
        if present {
            self.last_seen.store(now(), Ordering::Relaxed);
            self.armed.store(true, Ordering::Relaxed);
            // The phone is back: the next departure is a new event.
            self.locked_this_departure.store(false, Ordering::Relaxed);
            return;
        }
        if !self.enabled.load(Ordering::Relaxed) || !self.armed.load(Ordering::Relaxed) {
            return;
        }
        if self.locked_this_departure.load(Ordering::Relaxed) {
            return;
        }
        let away = now().saturating_sub(self.last_seen.load(Ordering::Relaxed));
        if away < self.grace_secs.load(Ordering::Relaxed) {
            return;
        }
        if self.idle_inhibited().await {
            // Log once, for the same reason we lock once.
            self.locked_this_departure.store(true, Ordering::Relaxed);
            tracing::info!(
                "phone has been away {away}s, but something holds an idle inhibit \
                 (caffeine@patapon.info is installed and does this). Not locking — an \
                 explicit 'keep this awake' outranks a proximity guess."
            );
            return;
        }
        match self.lock_session().await {
            Ok(()) => {
                self.locked_this_departure.store(true, Ordering::Relaxed);
                tracing::info!(away_secs = away, "phone away past the grace period; locked");
            }
            Err(e) => {
                // Do not set the once-flag: a lock that failed has not happened, and the
                // next tick should try again.
                tracing::warn!("proximity lock wanted to lock but could not: {e}");
            }
        }
    }

    pub async fn status(&self) -> ProximityStatus {
        let present = !self.sessions.list().await.is_empty();
        let enabled = self.enabled.load(Ordering::Relaxed);
        let armed = self.armed.load(Ordering::Relaxed);
        let last = self.last_seen.load(Ordering::Relaxed);
        let grace = self.grace_secs.load(Ordering::Relaxed);
        let away = (!present && last > 0).then(|| now().saturating_sub(last));

        let reason = if !enabled {
            Some("switched off. Enable with `orbitctl proximity on` — it is off by default \
                  because a false positive locks a machine someone is using."
                .to_string())
        } else if !armed {
            Some("waiting for the phone to connect at least once. Until then a departure \
                  cannot be distinguished from never having arrived."
                .to_string())
        } else if present {
            Some("phone is connected".to_string())
        } else if let Some(a) = away {
            if a < grace {
                Some(format!("phone away {a}s of the {grace}s grace period"))
            } else if self.locked_this_departure.load(Ordering::Relaxed) {
                Some("already acted on this departure; waiting for the phone to return"
                    .to_string())
            } else {
                Some("grace period elapsed; will act on the next tick".to_string())
            }
        } else {
            None
        };

        ProximityStatus {
            enabled,
            grace_secs: grace,
            armed,
            phone_present: present,
            away_for_secs: away,
            locked_this_departure: self.locked_this_departure.load(Ordering::Relaxed),
            reason,
        }
    }
}
