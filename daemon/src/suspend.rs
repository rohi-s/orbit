//! The strip follows the laptop into sleep, and comes back with it.
//!
//! ## Where this design comes from
//!
//! HyperHDR solves the same problem in `sources/suspend-handler/SuspendHandlerLinux.cpp`, and this
//! module follows it where it is right and departs from it in one place where it is not. Both facts
//! are worth writing down, because the departure is the part that makes this work.
//!
//! **Taken from HyperHDR:**
//!
//! * The signal is `PrepareForSleep(bool)` on `org.freedesktop.login1.Manager`, on the **system**
//!   bus. `true` means going down, `false` means coming back. There is no session-bus equivalent and
//!   no need for one — logind is what actually suspends the machine.
//! * **Resume is delayed.** HyperHDR waits three seconds (`QTimer::singleShot(3000, …)`) before
//!   turning anything back on, and that is not padding: on resume the Wi-Fi association has not
//!   completed, so an immediate write to a device on the LAN is a write into a dead interface. This
//!   is the single most valuable line in their file and the one I would not have thought to add.
//!
//! **Where this departs from HyperHDR:** HyperHDR takes **no inhibitor**. It subscribes to the
//! signal and, on the sleep edge, queues the shutdown asynchronously (`QUEUE_CALL_1`). Nothing makes
//! the kernel wait for that queued call to run, so whether the lights actually go out before the
//! machine freezes is a race against the suspend path — and one that gets worse the faster the
//! machine suspends. Losing it means the strip stays lit all night, which is exactly the failure this
//! feature exists to prevent.
//!
//! So this module holds a logind **delay** inhibitor (`Inhibit("sleep", …, "delay")`). While the
//! returned file descriptor is open, logind will not proceed with the suspend; dropping it is the
//! signal that we are done. That turns the race into a handshake. `InhibitDelayMaxSec` (5 s by
//! default) is the ceiling, and one HTTP POST is nowhere near it.
//!
//! The inhibitor is re-acquired on resume. A delay lock is consumed by being released, so without
//! that step the first suspend would be handled and every later one would be a race again.
//!
//! ## What gets saved
//!
//! The *source*, not the power bit. "Off, then on" would restore a strip that had been following the
//! screen to a plain static colour, which reads as the feature having half-worked. Restoring the
//! source restores what the user was actually looking at.
//!
//! A strip that was already off stays off on resume — the point is to leave the room as it was found,
//! and turning lights on in a dark room at 2 a.m. because a lid was lifted is worse than doing
//! nothing.
//!
//! ## The lock screen, which is the part that actually broke
//!
//! The first version of this module watched `PrepareForSleep` alone, restored three seconds after
//! resume, and **failed on the first real test**. The journal was unambiguous:
//!
//! ```text
//! Mutter refused to capture HDMI-1: org.freedesktop.DBus.Error.Failed: Session creation inhibited
//! ```
//!
//! Not the network — the *lock screen*. `org.gnome.desktop.screensaver lock-enabled` is true with
//! `lock-delay 0`, so the session locks the instant the machine resumes, and in Mutter that string has
//! exactly one source: `meta_remote_access_controller_inhibit_remote_access`, whose own documentation
//! reads *"Inhibits remote access sessions from being created and running. **Any active remote access
//! session will be terminated.**"* GNOME calls it when the shield goes up. So all three resume attempts
//! landed inside the lock and every one of them was refused for a reason that had nothing to do with
//! what the log claimed.
//!
//! HyperHDR gets this right, in the half of `SuspendHandlerLinux.cpp` skipped the first time round: it
//! watches `org.gnome.ScreenSaver`'s `ActiveChanged` on the **session** bus, separately from sleep, and
//! restarts its grabbers three seconds after the screen comes back. Its own error string says why —
//! *"COULD NOT REGISTER MONITOR STATE HANDLER NEEDED BY, FOR EXAMPLE, PIPEWIRE GRABBER (WHICH WONT WORK
//! AS A SERVICE)"*. That is this exact failure, named in their source.
//!
//! **And it is not only a resume problem.** Mutter *terminates* live sessions on lock, so screen-following
//! dies every time the screen locks — visible in the journal as `the screen grabber exited …
//! reason=None` minutes before any suspend. So unlock restores whenever the user's chosen source is a
//! capture that is not running, whether or not a sleep was involved.
//!
//! ## Why the lock screen was able to win, which is the real root cause
//!
//! The lock is what refused the three attempts, but it should not have mattered — and finding out why it
//! did is the more useful half of this. `main.rs` already runs a **20-second supervisor** that restarts
//! the engine whenever the persisted preference says lighting is wanted and nothing is running. It was
//! written for a strip that goes unreachable, and it would have restored this resume by itself within
//! twenty seconds of the screen unlocking.
//!
//! It did nothing, because the sleep path had switched it off. Turning the strip off through
//! `apply_source(…, "off")` persists *intent* — `ambient.json` to `{"enabled": false}`, `lights.json` to
//! `{"wanted": "off"}` — and the supervisor's own comment is explicit that *"the persisted preference is
//! the authority … so supervision can never fight the user"*. A sleeping laptop had been made
//! indistinguishable from a user who switched the lighting off, so the one mechanism that would have
//! recovered correctly stood down. See [`sleep_off`].
//!
//! The lesson generalises past this file: **a machine acting on the user's behalf must not write to the
//! store that records what the user asked for.** Recovery now has three independent chances — the resume
//! ladder, the unlock watcher, and the supervisor that was there all along.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::ambient::Ambient;
use crate::integration::wled::Wled;
use crate::plugin::lights::LightsPlugin;

/// How long to wait after resume before writing to the strip. HyperHDR's figure, and their reasoning
/// holds here: the network is not up yet.
const RESUME_SETTLE: Duration = Duration::from_secs(3);

/// How long to wait after the screen unlocks before rebuilding a capture.
///
/// HyperHDR's figure again, and the reason is the same shape as the resume one: the shield's own
/// teardown is not instant, and a `CreateSession` that races it is refused exactly as if the screen were
/// still locked.
const UNLOCK_SETTLE: Duration = Duration::from_secs(3);

/// Attempts at the restore, spaced [`RESUME_SETTLE`] apart.
///
/// HyperHDR gets one shot at a fixed three seconds. Three seconds is enough for Wi-Fi to associate on
/// this machine most of the time, but "most of the time" leaves the strip dark after a resume for no
/// reason the user can see. Retrying costs nothing when the first attempt works.
const RESUME_TRIES: u32 = 3;

/// What to restore on wake, given what was saved going down.
///
/// Pure so the one decision with a wrong answer can be tested: `None` means leave the strip alone.
fn restore_target(saved: Option<&str>) -> Option<&str> {
    match saved {
        // Nothing was saved, so nothing was observed, so there is nothing to claim about the strip.
        None => None,
        // It was off before the machine slept. Leaving it off is the correct restore.
        Some("off") => None,
        // The strip did not answer when we looked, so we never learned what it was showing. Turning
        // it on would be inventing a state; a device that was unreachable then may be unplugged now.
        Some("unknown") => None,
        Some(s) => Some(s),
    }
}

/// The source the strip is showing right now, in the phone's vocabulary.
///
/// `is_running` rather than `live_mode`: a running engine that is between frames — the audio path
/// hands the strip back after a stretch of silence — is still the source the user selected, and
/// coming back from sleep in the mode they chose is the right answer.
async fn current_source(wled: &Wled, ambient: &Arc<Ambient>) -> String {
    if ambient.is_running() {
        return crate::plugin::lights::source_for_mode(ambient.mode()).to_string();
    }
    let st = wled.status().await;
    if !st.reachable {
        return "unknown".to_string();
    }
    match st.on {
        Some(false) => "off".to_string(),
        // Reachable and on, or reachable without saying — either way it is lit by its own effect,
        // which is what `static` names.
        _ => "static".to_string(),
    }
}

/// Watch logind and drive the strip. Never returns; spawn it.
pub fn spawn(wled: Arc<Wled>, ambient: Arc<Ambient>, sessions: Arc<crate::protocol::session::Sessions>) {
    // Shared by both watchers. The sleep side writes it; the unlock side reads it and clears it when
    // the restore finally lands. Without this the two would each have half the story: sleep knows *what*
    // to put back, and only unlock knows *when* Mutter will allow it.
    let pending: Pending = Arc::new(Mutex::new(None));

    {
        let (w, a, p, sx) = (wled.clone(), ambient.clone(), pending.clone(), sessions.clone());
        tokio::spawn(async move {
            if let Err(e) = run_sleep(w, a, p, sx).await {
                // Not fatal. Everything else about the strip keeps working; only the sleep hook is
                // lost, and saying which one is lost is the difference between a bug report and a
                // shrug.
                tracing::warn!("the strip will not follow the laptop into sleep: {e}");
            }
        });
    }
    tokio::spawn(async move {
        if let Err(e) = run_lock(wled, ambient, pending).await {
            tracing::warn!(
                "screen-following will not come back by itself after the screen locks or the laptop \
                 resumes: {e}"
            );
        }
    });
}

/// The source still waiting to be put back, if any. See [`spawn`].
type Pending = Arc<Mutex<Option<String>>>;

async fn run_sleep(
    wled: Arc<Wled>,
    ambient: Arc<Ambient>,
    pending: Pending,
    sessions: Arc<crate::protocol::session::Sessions>,
) -> Result<(), String> {
    use futures_util::StreamExt;

    let conn = zbus::Connection::system()
        .await
        .map_err(|e| format!("cannot reach the system bus, so logind is unreachable: {e}"))?;
    let manager = zbus::Proxy::new(
        &conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await
    .map_err(|e| format!("cannot talk to logind: {e}"))?;

    let mut signals = manager
        .receive_signal("PrepareForSleep")
        .await
        .map_err(|e| format!("cannot subscribe to PrepareForSleep: {e}"))?;

    // Held for as long as we want logind to wait for us. `None` means we are not holding one, which
    // is a degraded but working mode — see the module note on HyperHDR.
    let mut lock = take_delay_lock(&manager).await;
    tracing::info!(
        inhibitor = lock.is_some(),
        "the strip now follows the laptop into sleep"
    );

    let mut saved: Option<String> = None;

    while let Some(msg) = signals.next().await {
        let going_to_sleep: bool = match msg.body().deserialize() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("PrepareForSleep carried something other than a bool: {e}");
                continue;
            }
        };

        if going_to_sleep {
            // Inline, not spawned. The whole reason the inhibitor exists is that this work must
            // finish before the machine goes down, and spawning it would hand the lock's lifetime to
            // a task that may not be scheduled again before the freeze.
            let now = current_source(&wled, &ambient).await;
            tracing::info!(source = %now, "the laptop is going to sleep; turning the strip off");
            saved = Some(now.clone());
            if now != "off" {
                sleep_off(&wled, &ambient).await;
                *pending.lock().await = Some(now);
            }
            // Released last, and explicitly: this is what tells logind to proceed.
            drop(lock.take());
        } else {
            // **Every peer session is closed here, before anything else on resume.**
            //
            // A socket that died during suspend still looks alive to this process, so `broadcast`
            // counts it and any caller then waits out its full timeout. Measured: an unlock
            // challenge sent two seconds after resume timed out after 25 s, where the same request
            // on a live link is answered in 6. Wake-on-LAN kept working throughout — it needs no
            // session — which is why this read as a broken unlock rather than a stale socket.
            //
            // Closed rather than probed: the phone reconnects on its own, and until it does callers
            // get an immediate and accurate "nobody is connected" instead of a silent 25 seconds.
            let closed = sessions.close_all().await;
            if closed > 0 {
                tracing::info!(
                    sessions = closed,
                    "the laptop woke; closing peer sessions so they reconnect rather than time out"
                );
            }

            // Re-armed before the restore, so a lid closed again during the settle wait is still a
            // handshake rather than a race.
            lock = take_delay_lock(&manager).await;
            let target = restore_target(saved.as_deref()).map(str::to_string);
            match target {
                None => tracing::info!(
                    was = saved.as_deref().unwrap_or("nothing observed"),
                    "the laptop woke; leaving the strip as it was"
                ),
                Some(t) => {
                    // Recorded *before* the attempt, so that if this ladder is refused by the lock
                    // screen the unlock watcher knows what is still owed. Cleared by whichever of the
                    // two succeeds first.
                    *pending.lock().await = Some(t.clone());
                    let (w, a, p) = (wled.clone(), ambient.clone(), pending.clone());
                    tokio::spawn(async move { restore(&w, &a, &t, &p).await });
                }
            }
        }
    }
    Err("logind stopped sending PrepareForSleep".to_string())
}

/// Turn the strip off for a suspend **without recording it as a preference**.
///
/// This is the fix for the first real failure of this module, and the cause was not the thing the log
/// blamed. `LightsPlugin::apply_source(…, "off")` was used here at first, which is the correct call for
/// a person selecting "off" — and exactly the wrong one for a machine going to sleep, because it
/// persists *intent*: `ambient.json` went to `{"enabled": false}` and `lights.json` to
/// `{"wanted": "off"}`.
///
/// Two consequences, and the second is the one that bit:
///
/// * The phone would show the user's chosen source as `off` after a suspend, silently replacing a
///   choice they never changed.
/// * **It disabled the mechanism that would have recovered on its own.** `main.rs` already runs a
///   20-second supervisor that restarts the engine whenever `recall_ambient_pref() == Some(true)` and
///   nothing is running — written for a strip that goes unreachable, and it would have handled this
///   resume perfectly. Its own comment says *"the persisted preference is the authority … so
///   supervision can never fight the user"*. Writing `enabled: false` here made a sleeping laptop look
///   exactly like a user who had switched the lighting off, so supervision correctly did nothing. The
///   three refused attempts were then the *only* recovery, and the lock screen refused all three.
///
/// So: stop the engine and cut the power, touch no preference file. Recovery then has three chances —
/// the resume ladder, the unlock watcher, and the supervisor that was always there.
///
/// The power write goes through the strip's own `on` flag, which means the sparkle dissolve plays. That
/// is deliberate and costs nothing: the strip is a separate device on its own supply, so it finishes the
/// animation whether or not this laptop is still awake to see it.
async fn sleep_off(wled: &Arc<Wled>, ambient: &Arc<Ambient>) {
    // Awaited before the power write, and in this order: `stop` now waits for the engine to be gone, and
    // a frame landing after the power-off would light the strip again on its way down.
    ambient.stop().await;
    if let Err(e) = wled.json_post("/json/state", serde_json::json!({ "on": false })).await {
        tracing::warn!("could not turn the strip off before sleep: {e}");
    }
}

/// Put the saved source back, giving the network — and the shield — time to get out of the way.
///
/// Clears `pending` on success. On failure it leaves it set, which is what hands the job to the unlock
/// watcher rather than dropping it.
async fn restore(wled: &Arc<Wled>, ambient: &Arc<Ambient>, target: &str, pending: &Pending) {
    for attempt in 1..=RESUME_TRIES {
        tokio::time::sleep(RESUME_SETTLE).await;
        match LightsPlugin::apply_source(wled, &Some(ambient.clone()), target).await {
            Ok(()) => {
                tracing::info!(source = %target, attempt, "the strip is back");
                *pending.lock().await = None;
                return;
            }
            // Reported verbatim, with no theory attached. The first version of this line asserted
            // "expected while Wi-Fi reassociates", and when it fired for real the cause was the lock
            // screen — so the log confidently sent the reader to the wrong place. The error text
            // already says what happened; this only says what is being waited for.
            Err(e) => tracing::info!(
                source = %target,
                attempt,
                "the strip is not back yet: {e}"
            ),
        }
    }
    // Not a failure to give up on: a `screen` source refused throughout is almost always the lock
    // screen, and the unlock watcher is holding this exact target for that moment.
    tracing::info!(
        source = %target,
        "could not restore the strip within {} attempts; still owed, and it will be retried when the \
         screen unlocks",
        RESUME_TRIES
    );
}

/// Watch the screen lock, and rebuild what it tore down.
///
/// Session bus, `org.gnome.ScreenSaver`, `ActiveChanged(bool)` — HyperHDR's signal, for HyperHDR's
/// reason. See the module note for why sleep alone is not enough.
async fn run_lock(wled: Arc<Wled>, ambient: Arc<Ambient>, pending: Pending) -> Result<(), String> {
    use futures_util::StreamExt;

    let conn = zbus::Connection::session()
        .await
        .map_err(|e| format!("cannot reach the session bus: {e}"))?;
    let saver = zbus::Proxy::new(
        &conn,
        "org.gnome.ScreenSaver",
        "/org/gnome/ScreenSaver",
        "org.gnome.ScreenSaver",
    )
    .await
    .map_err(|e| format!("cannot talk to the screensaver: {e}"))?;

    let mut signals = saver
        .receive_signal("ActiveChanged")
        .await
        .map_err(|e| format!("cannot subscribe to ActiveChanged: {e}"))?;

    tracing::info!("watching the screen lock, so a capture torn down by it comes back");

    while let Some(msg) = signals.next().await {
        let locked: bool = match msg.body().deserialize() {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("ActiveChanged carried something other than a bool: {e}");
                continue;
            }
        };
        if locked {
            // Nothing to do. Mutter has already terminated any capture session, and stopping the
            // engine from here would race that teardown for no gain — the engine notices its grabber
            // exiting on its own, which is how this bug was visible in the journal in the first place.
            tracing::debug!("the screen locked; any capture is being torn down by the compositor");
            continue;
        }

        // Two reasons to act, and they are genuinely different.
        //
        //  * Something is *owed* — a resume happened and its restore was refused. Put that back,
        //    whatever it is, including a source that needs no capture at all.
        //  * Nothing is owed, but the user's chosen source is a capture and no engine is running. That
        //    is the plain lock-and-come-back case, which never involved a suspend and which has been
        //    silently killing screen-following on every lock.
        let owed = pending.lock().await.clone();
        let target = match owed {
            Some(t) => Some(t),
            None => match crate::plugin::lights::recall_wanted_source() {
                // Only a capture source is rebuilt unasked. `static` and `off` are states the strip
                // holds by itself through a lock, so "restoring" them would be writing to the strip
                // for no reason every time the screen came back.
                Some(w) if needs_capture(&w) && !ambient.is_running() => Some(w),
                _ => None,
            },
        };
        let Some(target) = target else {
            tracing::debug!("the screen unlocked; nothing to rebuild");
            continue;
        };

        tracing::info!(source = %target, "the screen unlocked; rebuilding the capture");
        let (w, a, p) = (wled.clone(), ambient.clone(), pending.clone());
        tokio::spawn(async move {
            tokio::time::sleep(UNLOCK_SETTLE).await;
            match LightsPlugin::apply_source(&w, &Some(a), &target).await {
                Ok(()) => {
                    tracing::info!(source = %target, "the strip is back after unlock");
                    *p.lock().await = None;
                }
                Err(e) => tracing::warn!(
                    source = %target,
                    "still cannot restore the strip after unlock: {e}"
                ),
            }
        });
    }
    Err("the screensaver stopped sending ActiveChanged".to_string())
}

/// Whether this source needs a capture session, and so can be destroyed by a screen lock.
///
/// Named rather than inferred at the call site: `off` and `static` are states the strip holds on its own,
/// and rewriting them on every unlock would be a pointless HTTP POST at the least convenient moment.
fn needs_capture(source: &str) -> bool {
    matches!(source, "screen" | "music-perimeter" | "music-edge")
}

/// Ask logind to wait for us before suspending.
///
/// `delay` rather than `block`: a block inhibitor *prevents* suspend, which would be a spectacular way
/// for a lighting feature to stop a laptop from sleeping. A delay only asks for a few seconds, and
/// polkit grants it to a local session without a prompt.
async fn take_delay_lock(manager: &zbus::Proxy<'_>) -> Option<zbus::zvariant::OwnedFd> {
    match manager
        .call::<_, _, zbus::zvariant::OwnedFd>(
            "Inhibit",
            &("sleep", "orbit", "turning the LED strip off", "delay"),
        )
        .await
    {
        Ok(fd) => Some(fd),
        Err(e) => {
            // Worth a line every time rather than once: without the lock the off is a race, and if it
            // is ever seen to lose, this is the log entry that explains why.
            tracing::warn!(
                "no sleep-delay inhibitor, so turning the strip off races the suspend: {e}"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strip_that_was_off_stays_off() {
        // The feature is "leave the room as you found it", not "turn the lights on at 2 a.m."
        assert_eq!(restore_target(Some("off")), None);
    }

    #[test]
    fn a_source_we_never_observed_is_not_invented() {
        assert_eq!(restore_target(None), None);
        assert_eq!(restore_target(Some("unknown")), None);
    }

    #[test]
    fn only_capture_sources_are_rebuilt_unasked() {
        // The bug this guards is an HTTP POST to the strip on every single unlock: `static` and `off`
        // survive a lock untouched, so "restoring" them is pure noise at the worst moment.
        assert!(needs_capture("screen"));
        assert!(needs_capture("music-perimeter"));
        assert!(needs_capture("music-edge"));
        assert!(!needs_capture("static"));
        assert!(!needs_capture("off"));
        assert!(!needs_capture("unknown"));
    }

    #[test]
    fn the_mode_comes_back_not_just_the_power() {
        // The bug this guards: restoring "on" instead of the source, so a strip that had been
        // following the screen wakes up as a static colour and the feature looks half-built.
        assert_eq!(restore_target(Some("screen")), Some("screen"));
        assert_eq!(restore_target(Some("music-edge")), Some("music-edge"));
        assert_eq!(restore_target(Some("static")), Some("static"));
    }
}
