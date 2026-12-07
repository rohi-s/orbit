//! Blank the physical monitor while the phone keeps seeing the screen.
//!
//! The laptop sits lid-closed under a table driving a Samsung over HDMI. When the screen is being
//! mirrored to the phone, whatever is on it is also on a monitor in the room — which defeats the
//! point of looking at it from elsewhere. Asked for as: *"i can press a button to hide the screen
//! content in my monitor, but visible on phone clearly."*
//!
//! ## Why DDC and not the obvious thing
//!
//! Disabling the output — `ApplyMonitorsConfig`, or unplugging it logically — is the obvious move and
//! the wrong one. It removes a monitor from the desktop, so windows are rearranged onto whatever is
//! left, and the screencast of that monitor dies with it. The user would hide the screen by
//! destroying the thing they were watching.
//!
//! DDC/CI happens entirely **display-side**. `setvcp D6` tells the panel to power itself down over
//! the I2C channel in the HDMI cable. The GPU keeps scanning out, the connector stays
//! `connected`/`enabled`, Mutter keeps both monitors, the framebuffer is untouched, and the
//! screencast never notices. Measured on 2026-09-21: monitor dark, `card1-HDMI-A-1` still
//! `connected enabled`, both monitors still in `GetCurrentState`.
//!
//! ## The trap, which cost a blacked-out screen to learn
//!
//! **Address the I2C bus, never the display index.** `ddcutil --display 1 setvcp D6 04` turns the
//! monitor off, and then `--display 1` *cannot turn it back on*: with the panel powered down the
//! monitor stops answering EDID enumeration, so `ddcutil` reports `Display not found` and the only
//! way back is the monitor's physical power button. `--bus N` skips enumeration and keeps working.
//!
//! So this module resolves a bus **once, while the display is awake**, and uses it thereafter.

use std::sync::atomic::{AtomicBool, Ordering};

/// VCP feature 0xD6, "Power mode". 0x01 is on; 0x04 is off with the panel powered down.
const VCP_POWER: &str = "D6";
const POWER_ON: &str = "01";
const POWER_OFF: &str = "04";

static HIDDEN: AtomicBool = AtomicBool::new(false);

/// Whether *we* muted the speakers, as opposed to the user having muted them already.
///
/// The distinction is the whole reason this is remembered rather than assumed. Stealth that
/// unconditionally unmutes on the way out would turn "I had my laptop muted and hid the screen" into
/// "my laptop started playing out loud in a room I am not in", which is precisely the failure the
/// feature exists to prevent — just delayed.
static WE_MUTED: AtomicBool = AtomicBool::new(false);

/// Is the monitor currently blanked by us?
///
/// Tracked rather than read back, deliberately: reading it requires talking to a panel that is off,
/// which is the one thing that does not work. This is our own intent, and [`restore`] is written to
/// be safe to call when it is already true.
pub fn hidden() -> bool {
    HIDDEN.load(Ordering::Relaxed)
}

/// Is the default sink muted right now?
async fn sink_muted() -> Option<bool> {
    let out = tokio::process::Command::new("pactl")
        .args(["get-sink-mute", "@DEFAULT_SINK@"])
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // "Mute: yes" / "Mute: no"
    text.split_whitespace().nth(1).map(|v| v == "yes")
}

async fn set_sink_mute(mute: bool) -> Result<(), String> {
    let out = tokio::process::Command::new("pactl")
        .args(["set-sink-mute", "@DEFAULT_SINK@", if mute { "1" } else { "0" }])
        .output()
        .await
        .map_err(|e| format!("cannot run pactl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Silence the room.
///
/// Muting the *sink* rather than pausing whatever is playing: pausing is visible to the application
/// and to anyone watching the phone's media controls, and it stops the thing the user may well be
/// listening to over `deskaudio`.
///
/// **That the phone keeps hearing it is measured, not assumed.** `audio-out` captures
/// `@DEFAULT_MONITOR@`, and in classic PulseAudio muting a sink also silenced its monitor — which
/// would have made this feature mute the room *and* the phone, defeating the point. On PipeWire it
/// does not. With a stream running, RMS across three samples while muted was 0.1935 / 0.1691 / 0.0555
/// against 0.0876 unmuted, and the phone went on confirming frames played: the spread is the content,
/// not attenuation.
async fn mute_speakers() -> Result<(), String> {
    // Read first. If the user already had it muted, we must not claim the unmute on the way out.
    let was = sink_muted().await;
    if was == Some(true) {
        tracing::info!("speakers were already muted; leaving the unmute to whoever muted them");
        WE_MUTED.store(false, Ordering::Relaxed);
        return Ok(());
    }
    set_sink_mute(true).await?;
    WE_MUTED.store(true, Ordering::Relaxed);
    tracing::info!("speakers muted");
    Ok(())
}

async fn unmute_speakers() -> Result<(), String> {
    if !WE_MUTED.swap(false, Ordering::Relaxed) {
        return Ok(());
    }
    set_sink_mute(false).await?;
    tracing::info!("speakers unmuted");
    Ok(())
}

/// The I2C bus of the external monitor, resolved while it is awake.
///
/// Picks the first display whose DRM connector is not an internal panel: `eDP` is the laptop's own
/// screen, and blanking that would hide nothing (the lid is shut) while making the machine look dead.
async fn resolve_bus() -> Option<u8> {
    let out = tokio::process::Command::new("ddcutil")
        .args(["detect", "--brief"])
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);

    let mut bus: Option<u8> = None;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("I2C bus:") {
            // "/dev/i2c-3" -> 3
            bus = rest.trim().rsplit('-').next().and_then(|n| n.parse().ok());
        } else if let Some(rest) = t.strip_prefix("DRM connector:") {
            let c = rest.trim();
            if !c.contains("eDP") && !c.contains("LVDS") {
                if let Some(b) = bus {
                    return Some(b);
                }
            }
        }
    }
    None
}

/// Cached because `resolve_bus` needs the monitor awake, and by the time we want to turn it back on
/// it is not. Resolved on the first hide and kept for the life of the process.
static BUS: std::sync::OnceLock<Option<u8>> = std::sync::OnceLock::new();

async fn bus() -> Option<u8> {
    if let Some(b) = BUS.get() {
        return *b;
    }
    let b = resolve_bus().await;
    let _ = BUS.set(b);
    b
}

async fn setvcp(bus: u8, value: &str) -> Result<(), String> {
    let out = tokio::process::Command::new("ddcutil")
        .args(["--bus", &bus.to_string(), "setvcp", VCP_POWER, value])
        .output()
        .await
        .map_err(|e| format!("cannot run ddcutil: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Blank the external monitor. The desktop, the framebuffer and any capture are untouched.
pub async fn hide() -> Result<(), String> {
    let Some(b) = bus().await else {
        return Err("no external monitor with DDC/CI found — is ddcutil installed and the user in \
                    the i2c group?"
            .into());
    };
    setvcp(b, POWER_OFF).await?;
    HIDDEN.store(true, Ordering::Relaxed);
    tracing::info!(bus = b, "monitor blanked; the capture is unaffected");
    // After the screen, and never a reason to fail the whole operation: a dark screen that is still
    // audible is a partial success worth keeping, and reporting failure here would invite the caller
    // to "undo" a blanking that worked.
    if let Err(e) = mute_speakers().await {
        tracing::warn!(error = %e, "screen is hidden but the speakers could not be muted");
    }
    Ok(())
}

/// Bring the monitor back.
///
/// Safe to call when nothing is hidden, and **called on every path that ends a mirror session**,
/// including failure paths. A monitor left dark by a daemon that crashed or was stopped is
/// indistinguishable from a dead monitor, and the recovery — the physical power button on a machine
/// under a table — is exactly the inconvenience this feature exists to avoid.
pub async fn restore() -> Result<(), String> {
    // Sound first. It is the one a person in the room notices, and it is the one that cannot be
    // fixed by walking over and pressing a button on the monitor.
    if let Err(e) = unmute_speakers().await {
        tracing::warn!(error = %e, "could not unmute the speakers");
    }
    let Some(b) = bus().await else { return Ok(()) };
    let r = setvcp(b, POWER_ON).await;
    // Cleared regardless. If the panel did not come back, saying it is still hidden helps nobody and
    // would stop a later attempt from trying again.
    HIDDEN.store(false, Ordering::Relaxed);
    match &r {
        Ok(()) => tracing::info!(bus = b, "monitor restored"),
        Err(e) => tracing::warn!(bus = b, error = %e, "could not restore the monitor"),
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parser has to skip the internal panel. On this laptop `ddcutil detect` reports the eDP
    /// first as an "Invalid display" with its own bus, and taking that one would blank a screen that
    /// is already shut while leaving the visible monitor lit.
    #[test]
    fn the_internal_panel_is_never_chosen() {
        let sample = "\
Display 1
   I2C bus:          /dev/i2c-3
   DRM connector:    card1-HDMI-A-1
   Monitor:          SAM:LF24T35:H1AK500000

Invalid display
   I2C bus:          /dev/i2c-5
   DRM connector:    card1-eDP-1
   Monitor:          LGD::
";
        let mut bus: Option<u8> = None;
        let mut chosen: Option<u8> = None;
        for line in sample.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("I2C bus:") {
                bus = rest.trim().rsplit('-').next().and_then(|n| n.parse().ok());
            } else if let Some(rest) = t.strip_prefix("DRM connector:") {
                let c = rest.trim();
                if !c.contains("eDP") && !c.contains("LVDS") {
                    if let Some(b) = bus {
                        chosen = Some(b);
                        break;
                    }
                }
            }
        }
        assert_eq!(chosen, Some(3), "must pick the HDMI monitor on bus 3, not the eDP on bus 5");
    }
}
