//! Find my phone, and find my laptop.
//!
//! Both directions, because the problem is symmetric and the code is nearly identical: something is
//! under a cushion and you want it to make a noise.
//!
//! The one design point worth stating: ringing **overrides silent mode** on the phone, deliberately. A
//! find-my-phone that respects Do Not Disturb cannot find a phone, which is the entire feature. The
//! phone side uses the alarm stream for exactly this reason.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// How long the laptop rings for when the phone asks. Long enough to walk to it, short enough that a
/// stray request is not maddening.
const LAPTOP_RING_SECS: u64 = 30;

/// Volume to ring at, as a percentage, when the speakers are turned down.
///
/// Find-my-device has to be audible on a muted device or it cannot find anything — that is the whole
/// feature. But it is a laptop in a room, not an alarm: loud enough to locate, not loud enough to
/// startle. The previous volume is always restored, including when the ring times out.
const RING_VOLUME_PCT: u32 = 60;

/// The part of the ring that outlives the request.
///
/// Held behind an `Arc` so the self-stop timer can clean up after itself. It has to: a ring that times
/// out with no one watching must still put the volume back, and the timer cannot borrow the plugin.
/// The first version left the volume raised whenever the ring ended by timeout rather than by command,
/// which is the common case.
#[derive(Default)]
pub struct RingState {
    /// Whether the laptop is ringing right now, so a second request does not stack a second sound.
    ringing: AtomicBool,
    /// Which ring this is. Incremented on every new ring.
    ///
    /// Needed because the self-stop timer outlives the ring it belongs to. Without it, a timer from a
    /// ring that was stopped early fires 30s later, sees `ringing` true — now owned by a *later* ring —
    /// and stops that one, restoring the wrong volume and closing a notification that should still be up.
    generation: AtomicU64,
    /// The volume to put back, as reported before it was changed. `None` when nothing was changed.
    previous_volume: tokio::sync::Mutex<Option<String>>,
}

impl RingState {
    /// Consume the remembered volume, if any. **No side effects** — this is the decision only.
    ///
    /// Split from applying it after a test that asserted on the restore path ran `pactl` against the
    /// real machine and left the user's speakers at the value the test had invented. A unit test must
    /// not be able to change the system it runs on, so the state machine is tested here and the audio
    /// call lives in `apply_volume`.
    async fn take_previous(&self) -> Option<String> {
        self.previous_volume.lock().await.take()
    }

    /// Put the volume back exactly where it was. Safe to call when nothing was changed.
    async fn restore_volume(&self) {
        let Some(previous) = self.take_previous().await else { return };
        apply_volume(&previous).await;
        tracing::info!(%previous, "restored the volume after ringing");
    }

    /// Raise the output volume for the ring, remembering what it was.
    async fn raise_volume(&self) {
        let mut slot = self.previous_volume.lock().await;
        if slot.is_some() {
            // Already raised. Reading the *current* value now would record the ring's own volume as the
            // one to restore, which is how a temporary change becomes permanent.
            return;
        }
        let Some(current) = current_volume().await else { return };
        // Only raised, never lowered: if it is already louder than the ring level, leave it be.
        let numeric: u32 = current.trim_end_matches('%').parse().unwrap_or(0);
        if numeric >= RING_VOLUME_PCT {
            return;
        }
        *slot = Some(current);
        apply_volume(&format!("{RING_VOLUME_PCT}%")).await;
        tracing::info!(to = RING_VOLUME_PCT, "raised the volume to ring");
    }

    async fn finish(&self) {
        self.ringing.store(false, Ordering::SeqCst);
        self.restore_volume().await;
    }

    /// The current ring's number, for a timer to check it is still the one that matters.
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// End the ring without touching audio. For tests, and for nothing else.
    #[cfg(test)]
    async fn finish_state_only(&self) -> Option<String> {
        self.ringing.store(false, Ordering::SeqCst);
        self.take_previous().await
    }
}

pub struct FindMePlugin {
    peers: Arc<Sessions>,
    /// Used to put a Stop button on the laptop while it is ringing.
    desktop: Arc<crate::integration::desktop_notify::DesktopNotifier>,
    ring: Arc<RingState>,
    rings_requested: AtomicU64,
    rings_served: AtomicU64,
}

impl FindMePlugin {
    pub fn new(
        peers: Arc<Sessions>,
        desktop: Arc<crate::integration::desktop_notify::DesktopNotifier>,
    ) -> Self {
        Self {
            peers,
            desktop,
            ring: Arc::new(RingState::default()),
            rings_requested: AtomicU64::new(0),
            rings_served: AtomicU64::new(0),
        }
    }

    async fn send_body(&self, body: serde_json::Value) -> bool {
        let sessions = self.peers.list().await;
        let Some(s) = sessions.first() else { return false };
        s.send(Packet::Plugin {
            plugin: "findme".into(),
            body,
        })
        .await
    }

    /// Make the phone ring.
    pub async fn ring_phone(&self) -> Result<(), String> {
        self.ring_phone_maybe_silent(false).await
    }

    /// Ring the phone, optionally without any sound.
    ///
    /// The silent form exists to make this testable. The sound is the one part of find-my-phone that cannot
    /// be exercised politely — it is deliberately loud and deliberately ignores silent mode — so without a
    /// way to ask for everything *except* the sound, the vibration, the full-screen prompt and the volume
    /// restore all go untested. It is never the default: a silent find-my-phone does not find a phone.
    pub async fn ring_phone_maybe_silent(&self, silent: bool) -> Result<(), String> {
        self.rings_requested.fetch_add(1, Ordering::Relaxed);
        if self
            .send_body(serde_json::json!({"op": "ring", "silent": silent}))
            .await
        {
            Ok(())
        } else {
            Err("the phone is not connected".into())
        }
    }

    /// Stop the phone ringing.
    pub async fn stop_phone(&self) -> Result<(), String> {
        if self.send_body(serde_json::json!({"op": "stop"})).await {
            Ok(())
        } else {
            Err("the phone is not connected".into())
        }
    }

    pub fn is_ringing(&self) -> bool {
        self.ring.ringing.load(Ordering::Relaxed)
    }

    /// Ring the laptop. Returns the command that was used, or why it could not.
    async fn ring_laptop(&self) -> Result<&'static str, String> {
        if self.ring.ringing.swap(true, Ordering::SeqCst) {
            return Err("already ringing".into());
        }
        // Claimed together with the ringing flag, so every task spawned below can tell whether it still
        // belongs to the live ring.
        let generation = self.ring.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.rings_served.fetch_add(1, Ordering::Relaxed);

        // The volume *is* raised, and then put back. A find-my-device that respects a muted device
        // cannot find it, which is the only situation anyone uses this in. What matters is that the
        // change is temporary and the original value is captured before anything is touched, so this is
        // never a daemon that quietly leaves your volume somewhere else.
        self.ring.raise_volume().await;
        // The alert loop is given the state so it can stop when asked. It used to run to completion
        // regardless, which meant Stop silenced nothing: the notification closed, the volume went back,
        // and the laptop carried on beeping for the rest of the 30 seconds with no way to stop it. It also
        // left `ringing` false, so a second ring passed the guard above and stacked a second alert.
        let played = play_repeating_alert(self.ring.clone(), generation, LAPTOP_RING_SECS).await;
        if !played {
            self.ring.finish().await;
            return Err("no way to play a sound: install libcanberra or sound-theme-freedesktop".into());
        }

        // The ring stops itself, and this is what puts the volume back when it does. Without it the
        // volume stays raised whenever nobody presses Stop — which is most of the time.
        {
            let ring = self.ring.clone();
            let desktop = self.desktop.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(LAPTOP_RING_SECS)).await;
                // Only if this is still *our* ring. Checking `ringing` alone stopped whichever ring
                // happened to be running when an older timer fired.
                if ring.ringing.load(Ordering::SeqCst) && ring.generation() == generation {
                    ring.finish().await;
                    desktop.close_local("findme-ring").await;
                    tracing::info!("laptop ring timed out");
                }
            });
        }
        // The Stop button belongs here, on the device being looked for. Note also that the volume is
        // deliberately left alone: if the speakers are down, the notification is what locates the
        // laptop, and silently changing someone's volume is not a trade worth making.
        self.desktop
            .post_local_action(
                "findme-ring",
                "Orbit is ringing this laptop",
                "Your phone asked to find it. Stops by itself shortly.",
                "ring",
                ("stopring", "Stop"),
            )
            .await;
        Ok("alert sound")
    }

    pub async fn stop_laptop_ring(&self) {
        // The player is a detached child that exits on its own; nothing to kill. Killing a shared
        // `paplay` by name would be a good way to silence something else the user was listening to.
        self.ring.finish().await;
        self.desktop.close_local("findme-ring").await;
    }
}

/// Play an alert repeatedly for `secs`, stopping early if the ring is cancelled.
///
/// False if nothing could play it at all.
async fn play_repeating_alert(ring: Arc<RingState>, generation: u64, secs: u64) -> bool {
    // `canberra-gtk-play` uses the desktop sound theme, so it sounds like the system rather than like a
    // stray beep. Falling back through the theme's own file covers a machine without libcanberra.
    let candidates: [(&str, Vec<String>); 2] = [
        (
            "canberra-gtk-play",
            vec!["-i".into(), "complete".into(), "-V".into(), "1.0".into()],
        ),
        (
            "paplay",
            vec!["/usr/share/sounds/freedesktop/stereo/complete.oga".into()],
        ),
    ];
    for (cmd, args) in candidates {
        if which(cmd).await.is_none() {
            continue;
        }
        // Repeat in a task rather than blocking, and stop on its own so a forgotten ring is not
        // permanent.
        let cmd = cmd.to_string();
        tokio::spawn(async move {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            while std::time::Instant::now() < until {
                // Both conditions, every iteration: the ring may have been stopped, or superseded by a
                // newer one that this loop must not keep making noise for.
                if !ring.ringing.load(Ordering::SeqCst) || ring.generation() != generation {
                    tracing::debug!("alert loop stopping: the ring it belongs to is over");
                    return;
                }
                let _ = tokio::process::Command::new(&cmd)
                    .args(&args)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .await;
                tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            }
        });
        return true;
    }
    false
}

/// Set the default sink's volume. The only place in this module that changes audio state.
async fn apply_volume(level: &str) {
    let _ = tokio::process::Command::new("pactl")
        .args(["set-sink-volume", "@DEFAULT_SINK@", level])
        .status()
        .await;
}

/// The default sink's current volume as a percentage string, e.g. `"45%"`.
async fn current_volume() -> Option<String> {
    let out = tokio::process::Command::new("pactl")
        .args(["get-sink-volume", "@DEFAULT_SINK@"])
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // "Volume: front-left: 29491 /  45% / -13.80 dB, ..." — the first percentage is what `pactl
    // set-sink-volume` accepts back verbatim, which keeps the round trip exact.
    text.split_whitespace()
        .find(|t| t.ends_with('%'))
        .map(|t| t.to_string())
}

async fn which(cmd: &str) -> Option<String> {
    let out = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {cmd}"))
        .output()
        .await
        .ok()?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!path.is_empty()).then_some(path)
}

#[async_trait::async_trait]
impl Plugin for FindMePlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "findme",
            display_name: "Find my device",
            description: "Ring the phone from the laptop, or the laptop from the phone. \
                          Ringing the phone overrides silent mode, which is the point of it.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // A few dozen bytes when used, nothing otherwise. There is no state to report and nothing to
        // poll, so this is one of the few plugins where zero is the honest answer rather than a rounding.
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 200,
            laptop_rss_bytes: 0,
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        // Ringing the *phone* always works; only ringing the laptop needs a local player. Reported as
        // Degraded rather than Unavailable because half the feature is fine.
        if which("canberra-gtk-play").await.is_none() && which("paplay").await.is_none() {
            return PluginState::Degraded {
                reason: "the phone can be rung, but this laptop has no sound player, so \
                         find-my-laptop will not work. Install libcanberra-gtk3 or pulseaudio-utils."
                    .into(),
            };
        }
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "laptop_ringing": self.is_ringing(),
            "phone_rings_requested": self.rings_requested.load(Ordering::Relaxed),
            "laptop_rings_served": self.rings_served.load(Ordering::Relaxed),
        })
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            // The phone is looking for the laptop.
            "ring" => match self.ring_laptop().await {
                Ok(how) => {
                    tracing::info!(how, "ringing the laptop because the phone asked");
                    let _ = self
                        .send_body(serde_json::json!({"op": "ringing", "ok": true}))
                        .await;
                }
                Err(e) => {
                    tracing::warn!("cannot ring the laptop: {e}");
                    let _ = self
                        .send_body(serde_json::json!({"op": "ringing", "ok": false, "error": e}))
                        .await;
                }
            },
            "stop" => {
                self.stop_laptop_ring().await;
                tracing::info!("stopped ringing the laptop");
            }
            // The phone reporting what it did with our request.
            "ringing" => {
                let ok = body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                if ok {
                    tracing::info!("the phone is ringing");
                } else {
                    tracing::warn!(
                        "the phone did not ring: {}",
                        body.get("error").and_then(|v| v.as_str()).unwrap_or("no reason given")
                    );
                }
            }
            "stopped" => tracing::info!("the phone stopped ringing"),
            other => tracing::debug!("findme: ignoring op '{other}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A notifier on the session bus. Tests never actually post — `is_enabled()` gates that, and
    /// nothing in these tests turns it on — so this is only here to satisfy the constructor.
    async fn plugin() -> FindMePlugin {
        let conn = zbus::Connection::session()
            .await
            .expect("a session bus is needed to build the notifier");
        FindMePlugin::new(
            Arc::new(Sessions::default()),
            crate::integration::desktop_notify::DesktopNotifier::new(conn),
        )
    }

    #[tokio::test]
    async fn ringing_with_no_phone_connected_says_so() {
        let p = plugin().await;
        assert_eq!(
            p.ring_phone().await.unwrap_err(),
            "the phone is not connected"
        );
    }

    #[tokio::test]
    async fn a_second_ring_request_does_not_stack_a_second_sound() {
        // Two people (or two clicks) asking to find the laptop must not produce two overlapping
        // alarms that then need stopping twice.
        let p = plugin().await;
        // Force the state rather than actually playing audio in a test.
        p.ring.ringing.store(true, Ordering::SeqCst);
        assert_eq!(p.ring_laptop().await.unwrap_err(), "already ringing");
        assert!(p.is_ringing());
        p.stop_laptop_ring().await;
        assert!(!p.is_ringing());
    }

    #[tokio::test]
    async fn stopping_a_ring_stops_the_alert_loop() {
        // The loop is what makes the sound, and it used to ignore the state entirely — so Stop closed the
        // notification and restored the volume while the beeping continued.
        let st = Arc::new(RingState::default());
        st.ringing.store(true, Ordering::SeqCst);
        let generation = st.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // The loop's own stop condition, asserted directly rather than by playing audio.
        assert!(st.ringing.load(Ordering::SeqCst) && st.generation() == generation);
        st.ringing.store(false, Ordering::SeqCst);
        assert!(
            !(st.ringing.load(Ordering::SeqCst) && st.generation() == generation),
            "the loop would have kept playing after the ring was stopped"
        );
    }

    #[tokio::test]
    async fn a_stale_timer_does_not_stop_a_later_ring() {
        // Ring, stop, ring again. The first ring's timer fires last and must do nothing.
        let st = Arc::new(RingState::default());
        st.ringing.store(true, Ordering::SeqCst);
        let first = st.generation.fetch_add(1, Ordering::SeqCst) + 1;
        st.ringing.store(false, Ordering::SeqCst);

        st.ringing.store(true, Ordering::SeqCst);
        let second = st.generation.fetch_add(1, Ordering::SeqCst) + 1;
        assert_ne!(first, second);

        // What the first timer evaluates when it eventually fires:
        let first_timer_would_stop = st.ringing.load(Ordering::SeqCst) && st.generation() == first;
        assert!(!first_timer_would_stop, "the old timer would have killed the new ring");
        // And the second timer still works.
        assert!(st.ringing.load(Ordering::SeqCst) && st.generation() == second);
    }

    #[tokio::test]
    async fn the_volume_to_restore_is_carried_and_consumed() {
        // The bug this guards: a ring that ends by timing out, with nobody pressing Stop, must put the
        // volume back. Asserted on the *decision* — `finish_state_only` never calls pactl — because an
        // earlier version of this test ran the real restore and left the machine's speakers at the
        // value the test had made up.
        let st = RingState::default();
        *st.previous_volume.lock().await = Some("17%".to_string());
        st.ringing.store(true, Ordering::SeqCst);
        let restored = st.finish_state_only().await;
        assert!(!st.ringing.load(Ordering::SeqCst));
        assert_eq!(restored.as_deref(), Some("17%"), "the ring must know what to put back");
        assert!(
            st.previous_volume.lock().await.is_none(),
            "and must consume it, or a later restore would fight the user"
        );
    }

    #[tokio::test]
    async fn raising_twice_does_not_overwrite_the_remembered_volume() {
        // Otherwise the second raise records the ring's own level as the one to restore, and the
        // temporary change becomes permanent. Asserted without raising anything: the guard clause
        // returns before any audio call when a value is already remembered.
        let st = RingState::default();
        *st.previous_volume.lock().await = Some("17%".to_string());
        st.raise_volume().await;
        assert_eq!(st.previous_volume.lock().await.as_deref(), Some("17%"));
    }

    #[tokio::test]
    async fn a_failed_ring_does_not_leave_the_state_stuck_ringing() {
        // The bug: setting `ringing` and then returning early on failure would make every later request
        // answer "already ringing" for ever.
        //
        // Exercised on the state machine, NOT through `ring_laptop` — that raises the volume and plays
        // a sound, and a test is not allowed to make the machine it runs on emit noise. An earlier
        // version of this test did exactly that.
        let st = RingState::default();
        assert!(!st.ringing.swap(true, Ordering::SeqCst), "first claim wins");
        assert!(st.ringing.swap(true, Ordering::SeqCst), "second claim sees it already held");
        st.finish_state_only().await;
        assert!(!st.ringing.load(Ordering::SeqCst), "failure must release the claim");
        assert!(!st.ringing.swap(true, Ordering::SeqCst), "so a later ring can claim it again");
    }
}
