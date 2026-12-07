//! Reaching the phone over the USB cable, when there is one.
//!
//! ## Why this exists
//!
//! Measured on the phone, 2026-09-07: associated at **2417 MHz — 2.4 GHz, channel 2 — 72 Mbps,
//! -73 dBm**. Every slow transfer, stuttering mirror and dropped datagram had been crossing that. The
//! user cannot move to 5 GHz at present, so the useful question became: is there another path?
//!
//! There is, and the phone is plugged in anyway. `adb reverse` maps one of the laptop's ports into the
//! phone's own loopback, so the phone dials `127.0.0.1:5290` and reaches this daemon through the cable
//! with no network involved. Verified before any code was written — `toybox nc -w 2 127.0.0.1 5290` on
//! the phone answered `CONNECTED`.
//!
//! ## Why it is an advertised address rather than a second mechanism
//!
//! The phone already tries the addresses in an announcement in order, and the daemon already orders them
//! by [`TransportKind::preference`]. So the cable does not need new negotiation, a new socket or a new
//! handshake: it needs `127.0.0.1` to appear at the front of the list while the tunnel is up, and to
//! disappear when it is not. One candidate among several, chosen by machinery that already exists and is
//! already tested.
//!
//! `127.0.0.1` is meaningless as an advertised address to any peer that is *not* on the other end of the
//! tunnel — it resolves to that peer's own loopback and the connection is refused in a millisecond, after
//! which it tries the next address. That is why advertising it unconditionally would be merely wasteful
//! rather than harmful; it is still only advertised while a tunnel exists, because a wasted attempt on
//! every reconnect is a real cost when the alternative is free.
//!
//! ## What this is not
//!
//! **`adb reverse` requires USB debugging, so this is a developer convenience and not a shipped
//! feature.** The device reports `android.hardware.usb.accessory`, so the shipping form of a USB link is
//! AOA — the app receives the connection through `UsbAccessory` and the laptop speaks the accessory
//! protocol, with no ADB and no developer mode. That is a larger piece of work and is recorded in
//! `docs/ADB_SETUP.md` and backlog #71. This module exists because it is cheap, it works today, and it
//! makes the *rest* of the plumbing — a USB-preferred candidate, failover when the cable is pulled —
//! real and testable now rather than after that work.

use std::process::Stdio;

/// The loopback address the phone dials to reach us through the tunnel.
pub const TUNNEL_ADDR: &str = "127.0.0.1";

/// Is `adb` even present? Absence is an ordinary state, not an error — most installs will not have it.
pub async fn adb_available() -> bool {
    tokio::process::Command::new("adb")
        .arg("version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Serial numbers of attached devices in the `device` state.
///
/// Deliberately ignores `unauthorized` and `offline`: a phone that has not had its debugging prompt
/// accepted cannot carry a tunnel, and treating it as available would mean advertising a loopback
/// address that never answers.
pub async fn attached_devices() -> Vec<String> {
    let Ok(out) = tokio::process::Command::new("adb")
        .arg("devices")
        .output()
        .await
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .skip(1) // "List of devices attached"
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let serial = it.next()?;
            let state = it.next()?;
            (state == "device").then(|| serial.to_string())
        })
        .collect()
}

/// Establish the reverse tunnel for `port` on one device. Idempotent — asking twice is harmless.
pub async fn open_tunnel(serial: &str, port: u16) -> Result<(), String> {
    let spec = format!("tcp:{port}");
    let out = tokio::process::Command::new("adb")
        .args(["-s", serial, "reverse", &spec, &spec])
        .output()
        .await
        .map_err(|e| format!("cannot run adb: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
}

/// Remove it again. Failure is ignored on purpose: the tunnel goes away by itself when the cable is
/// pulled or `adb` restarts, so "it was already gone" is the common case and not worth reporting.
pub async fn close_tunnel(serial: &str, port: u16) {
    let spec = format!("tcp:{port}");
    let _ = tokio::process::Command::new("adb")
        .args(["-s", serial, "reverse", "--remove", &spec])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

/// Is a tunnel for `port` currently listed on this device?
///
/// Asked rather than assumed, because `adb` restarting silently drops every reverse it held. Without
/// this check the daemon would go on advertising a loopback address that stopped working, and the phone
/// would spend a refused connection on it before every reconnect.
pub async fn tunnel_present(serial: &str, port: u16) -> bool {
    let Ok(out) = tokio::process::Command::new("adb")
        .args(["-s", serial, "reverse", "--list"])
        .output()
        .await
    else {
        return false;
    };
    let want = format!("tcp:{port} tcp:{port}");
    String::from_utf8_lossy(&out.stdout).contains(&want)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parser is the part that can be wrong without anyone noticing, so it is tested against the
    /// real shapes `adb devices` emits.
    fn parse(text: &str) -> Vec<String> {
        text.lines()
            .skip(1)
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let serial = it.next()?;
                let state = it.next()?;
                (state == "device").then(|| serial.to_string())
            })
            .collect()
    }

    #[test]
    fn an_attached_device_is_found() {
        let out = "List of devices attached\nRZGL80M6QXN\tdevice usb:1-5 product:a17xins\n";
        assert_eq!(parse(out), vec!["RZGL80M6QXN"]);
    }

    /// **An unauthorised phone must not count.** Its debugging prompt has not been accepted, so it
    /// cannot carry a tunnel — and treating it as usable means advertising a loopback address that never
    /// answers, which costs a refused connection on every reconnect.
    #[test]
    fn unauthorised_and_offline_devices_are_ignored() {
        let out = "List of devices attached\nAAA\tunauthorized\nBBB\toffline\nCCC\tdevice\n";
        assert_eq!(parse(out), vec!["CCC"]);
    }

    #[test]
    fn no_devices_is_empty_rather_than_an_error() {
        assert!(parse("List of devices attached\n").is_empty());
        assert!(parse("").is_empty());
    }

    #[test]
    fn several_devices_are_all_returned() {
        let out = "List of devices attached\nAAA\tdevice\nBBB\tdevice\n";
        assert_eq!(parse(out), vec!["AAA", "BBB"]);
    }
}

/// The first attached device carrying a live tunnel for `port`, if any.
///
/// Used by the announcement path, so it has to be cheap and quiet: it runs every five seconds while
/// nothing is connected. Two `adb` invocations when a phone is plugged in, none when `adb` is absent —
/// which is the common case and is checked first.
pub async fn tunnelled_device(port: u16) -> Option<String> {
    if !adb_available().await {
        return None;
    }
    for serial in attached_devices().await {
        if tunnel_present(&serial, port).await {
            return Some(serial);
        }
    }
    None
}

/// Keep a tunnel open for every attached device, for as long as this runs.
///
/// A supervisor rather than a one-shot, because `adb` restarting drops every reverse it held and a
/// cable can be unplugged and replugged at any time. Re-checking is two cheap subprocesses; noticing
/// only at startup would mean the cable worked once per boot.
pub async fn supervise(port: u16) {
    const EVERY: std::time::Duration = std::time::Duration::from_secs(10);
    let mut announced: Vec<String> = Vec::new();
    loop {
        if adb_available().await {
            let devices = attached_devices().await;
            for serial in &devices {
                if tunnel_present(serial, port).await {
                    continue;
                }
                match open_tunnel(serial, port).await {
                    Ok(()) => {
                        if !announced.contains(serial) {
                            tracing::info!(
                                serial,
                                port,
                                "opened a USB tunnel; the phone can now reach us over the cable"
                            );
                            announced.push(serial.clone());
                        }
                    }
                    // Debug, not warn: a phone in the middle of accepting its debugging prompt fails
                    // here on every cycle, and a line every ten seconds for a transient state is noise.
                    Err(e) => tracing::debug!(serial, "could not open a USB tunnel: {e}"),
                }
            }
            announced.retain(|s| devices.contains(s));
        }
        tokio::time::sleep(EVERY).await;
    }
}
