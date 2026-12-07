//! The lock screen: is it up, and how to make it ask for a password.
//!
//! Shared because two very different places need it. `plugin::screenmirror` answers a *request* to
//! capture, and `stream` discovers the same fact much later and much more bluntly — as
//! `org.freedesktop.DBus.Error.Failed: Session creation inhibited` from Mutter, several layers below
//! anything that knows a phone is waiting.

/// Is the screen locked right now?
///
/// Asked live rather than tracked: this runs once per decision, a stale answer would be worse than a
/// slow one, and a daemon restarted while the screen was locked would otherwise believe it was not.
///
/// **Two sources, logind first.** `UNLOCK_DESIGN.md` records logind's `LockedHint` as the
/// authoritative signal, and it is the one that survives things `org.gnome.ScreenSaver` does not:
/// gnome-shell being replaced, the session being switched to the greeter's VT, or the session bus
/// proxy being slow to come back after a long suspend. GNOME's `GetActive` remains as a fallback
/// because it is the only answer on a machine where logind cannot name this session.
///
/// This used to ask GNOME alone, and the failure mode was invisible: a failed call returns `None`,
/// every caller reads `!= Some(true)` as "not locked", and a remote unlock is dropped **silently**.
/// The symptom was a phone whose unlock did nothing after the laptop had slept for hours, while
/// wake-on-LAN worked — because waking needs no D-Bus at all.
///
/// `None` still means the question could not be answered by either source. Callers treat that as
/// "not locked", because refusing on a failed call would break mirroring on every machine where the
/// lock is somebody else's business — but it is now logged rather than swallowed.
pub async fn locked() -> Option<bool> {
    match locked_via_logind().await {
        Some(v) => return Some(v),
        None => tracing::debug!("logind could not answer LockedHint; falling back to GNOME"),
    }
    match locked_via_gnome().await {
        Some(v) => Some(v),
        None => {
            tracing::warn!(
                "neither logind nor org.gnome.ScreenSaver could report the lock state; \
                 treating the screen as unlocked, which will silently drop a remote unlock"
            );
            None
        }
    }
}

/// logind's `LockedHint` for this process's own session.
///
/// The **system** bus, so it does not depend on a session bus that may not be reachable. `auto` is
/// logind's alias for the caller's session, which avoids having to discover the session id and gets
/// the right answer when several are present.
async fn locked_via_logind() -> Option<bool> {
    let conn = zbus::Connection::system().await.ok()?;
    let mgr = zbus::Proxy::new(
        &conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1/session/auto",
        "org.freedesktop.DBus.Properties",
    )
    .await
    .ok()?;
    let v: zbus::zvariant::OwnedValue = mgr
        .call("Get", &("org.freedesktop.login1.Session", "LockedHint"))
        .await
        .ok()?;
    bool::try_from(v).ok()
}

/// `org.gnome.ScreenSaver` on the **session** bus — the same name `suspend.rs` watches
/// `ActiveChanged` on.
async fn locked_via_gnome() -> Option<bool> {
    let conn = zbus::Connection::session().await.ok()?;
    let saver = zbus::Proxy::new(
        &conn,
        "org.gnome.ScreenSaver",
        "/org/gnome/ScreenSaver",
        "org.gnome.ScreenSaver",
    )
    .await
    .ok()?;
    saver.call("GetActive", &()).await.ok()
}

/// Path to the privileged helper that wakes the lock screen.
const GREETER_WAKE: &str = "/usr/local/bin/orbit-greeter-wake";

/// Wake the greeter so its PAM conversation starts, which is what raises the phone's prompt.
///
/// **This authenticates nothing and cannot.** It presses Escape and Space on a `/dev/uinput` device
/// below the compositor, exactly as a person at the machine would; the unlock still needs a fresh
/// fingerprint verified against `/etc/orbit/unlock.pub` by a helper this daemon does not control.
///
/// It replaced an earlier `ScreenSaver.SetActive(false)` that was assumed to do this and was measured
/// to unlock the session outright, with no challenge and no signature. See GOTCHAS.
pub async fn wake() -> Result<(), String> {
    let out = tokio::process::Command::new(GREETER_WAKE)
        .output()
        .await
        .map_err(|e| format!("cannot run {GREETER_WAKE}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}

/// Wake the greeter and wait for somebody to answer it.
///
/// Returns `true` if the screen became unlocked within `wait`.
///
/// The waiting is the point. A phone that asked to see the screen of a locked laptop wants the
/// screen, not an error — so the useful behaviour is to raise the prompt, let the human give their
/// fingerprint, and then carry on as though the lock had never been there. Anything less makes the
/// user open the app twice for one intention.
pub async fn wake_and_wait(wait: std::time::Duration) -> bool {
    if let Err(e) = wake().await {
        tracing::warn!(error = %e, "could not wake the greeter");
        return false;
    }
    tracing::info!(
        seconds = wait.as_secs(),
        "woke the greeter; waiting for the unlock before starting the capture"
    );
    let deadline = tokio::time::Instant::now() + wait;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if locked().await == Some(false) {
            tracing::info!("unlocked; the capture can start");
            // Mutter drops the remote-access inhibit when the shield goes, but the two are not
            // simultaneous: a `CreateSession` issued in the same instant still loses. Measured at
            // well under a second; a second is cheap against a capture that would otherwise fail.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            return true;
        }
    }
    tracing::info!("the unlock prompt went unanswered; not starting the capture");
    false
}
