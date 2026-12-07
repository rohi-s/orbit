//! Laptop-side capability probing.
//!
//! Everything here is measured on the running system, never assumed. Each probe
//! is independently fallible — a missing tool degrades one capability rather than
//! failing the whole manifest, because the daemon must still start and report
//! *why* something is unavailable (PROJECT_PLAN §3.2).

use std::process::Stdio;
use tokio::process::Command;

use super::manifest::*;

/// Run a command, returning stdout on success. Never panics; a missing binary is
/// just `None`, which callers translate into an Unavailable with a reason.
async fn output(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    if out.status.success() || !out.stdout.is_empty() {
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        None
    }
}

async fn read(path: &str) -> Option<String> {
    tokio::fs::read_to_string(path).await.ok()
}

/// `/sys/kernel/security/lockdown` looks like `none [integrity] confidentiality`
/// — the active mode is the bracketed one.
pub async fn probe_lockdown() -> Lockdown {
    match read("/sys/kernel/security/lockdown").await {
        Some(s) if s.contains("[none]") => Lockdown::None,
        Some(s) if s.contains("[integrity]") => Lockdown::Integrity,
        Some(s) if s.contains("[confidentiality]") => Lockdown::Confidentiality,
        _ => Lockdown::Unknown,
    }
}

/// Phone-as-webcam. Reports lockdown state explicitly, because "Secure Boot was
/// re-enabled" is the one failure mode that is otherwise invisible.
pub async fn probe_virtual_camera(lockdown: Lockdown) -> VirtualCamera {
    let modules = read("/proc/modules").await.unwrap_or_default();
    let loaded = modules.lines().any(|l| l.starts_with("v4l2loopback"));

    // Find the loopback by card label rather than guessing a device number.
    // There is no /dev/v4l/by-id/ entry for it (platform device, not USB).
    let mut device = None;
    if loaded {
        if let Some(list) = output("v4l2-ctl", &["--list-devices"]).await {
            let mut want = false;
            for line in list.lines() {
                if line.contains("v4l2loopback") {
                    want = true;
                } else if want && line.trim_start().starts_with("/dev/video") {
                    device = Some(line.trim().to_string());
                    break;
                } else if !line.trim().is_empty() && !line.starts_with('\t') && !line.starts_with(' ') {
                    want = false;
                }
            }
        }
    }

    let state = if loaded && device.is_some() {
        Availability::Available
    } else if loaded {
        Availability::degraded(
            "v4l2loopback is loaded but no device node was found; \
             check `v4l2-ctl --list-devices`",
        )
    } else if matches!(lockdown, Lockdown::Integrity | Lockdown::Confidentiality) {
        // This is the exact Phase 0 failure, now detectable rather than mysterious.
        Availability::unavailable(
            "v4l2loopback is not loaded and kernel lockdown is active. \
             Secure Boot rejects the locally-signed akmods module \
             (\"Key was rejected by service\"). Either disable Secure Boot, or enroll \
             /etc/pki/akmods/certs/public_key.der with mokutil and confirm at the \
             pre-boot MOK screen.",
        )
    } else {
        Availability::unavailable(
            "v4l2loopback is not loaded. Try `sudo modprobe v4l2loopback`.",
        )
    };

    VirtualCamera { state, device, module_loaded: loaded, lockdown }
}

/// Parse `vainfo` into the codec matrix. We care about entrypoints, not just
/// profiles: VLD = decode, EncSlice = encode, EncSliceLP = low-power encode.
pub async fn probe_codecs() -> CodecMatrix {
    let mut m = CodecMatrix::default();
    let Some(info) = output("vainfo", &[]).await else { return m };
    for line in info.lines() {
        let has_enc = line.contains("VAEntrypointEncSlice");
        let has_lp = line.contains("VAEntrypointEncSliceLP");
        let has_dec = line.contains("VAEntrypointVLD");
        if line.contains("VAProfileH264") {
            m.h264_decode |= has_dec;
            m.h264_encode |= has_enc || has_lp;
            m.h264_encode_lowpower |= has_lp;
        } else if line.contains("VAProfileHEVC") {
            m.hevc_decode |= has_dec;
            m.hevc_encode |= has_enc || has_lp;
        } else if line.contains("VAProfileAV1") {
            m.av1_decode |= has_dec;
            m.av1_encode |= has_enc || has_lp;
        } else if line.contains("VAProfileVP9") {
            m.vp9_decode |= has_dec;
        }
    }
    m
}

/// Does a single GStreamer element exist? `gst-inspect-1.0 <element>` exits
/// non-zero when it does not.
async fn has_element(name: &str) -> bool {
    Command::new("gst-inspect-1.0")
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

/// GStreamer elements. Probed by name because VA naming changed across versions
/// (§1.2a), so hardcoding a version check would be wrong.
pub async fn probe_media() -> MediaPipeline {
    // Probe concurrently — five process spawns is the slowest part of startup.
    let (pipewiresrc, vapostproc, vah264lpenc, vah264dec, vah265enc) = tokio::join!(
        has_element("pipewiresrc"),
        has_element("vapostproc"),
        has_element("vah264lpenc"),
        has_element("vah264dec"),
        has_element("vah265enc"),
    );
    let gstreamer_version = output("gst-inspect-1.0", &["--version"])
        .await
        .and_then(|s| s.lines().nth(1).map(|l| l.trim().to_string()));

    MediaPipeline {
        pipewiresrc,
        vapostproc,
        vah264lpenc,
        vah264dec,
        vah265enc,
        gstreamer_version,
    }
}

/// A2DP sink = laptop as a Bluetooth speaker. The decisive evidence is the
/// adapter advertising the Audio Sink UUID (0000110b), which PipeWire's bluez5
/// monitor registers.
pub async fn probe_audio() -> AudioCapabilities {
    let a2dp_sink = output("bluetoothctl", &["show"])
        .await
        .map(|s| s.to_lowercase().contains("audio sink"))
        .unwrap_or(false);

    // snd-aloop is in-tree and Fedora-signed, so it loads regardless of lockdown.
    let aloop = output("modinfo", &["-F", "filename", "snd-aloop"])
        .await
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);

    AudioCapabilities { a2dp_sink, snd_aloop_available: aloop }
}

/// HyperHDR on 127.0.0.1:19444, no auth (`localApiAuth:false`). We ask for
/// serverinfo and read back the grabber priority so the effects code knows what
/// number to inject below.
pub async fn probe_ambient() -> AmbientLight {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut a = AmbientLight::default();

    // Probed BEFORE the HyperHDR connect, not after it. The two are independent routes to the same
    // strip, and this line used to sit below — where three early returns stand between it and the top,
    // so on any machine without HyperHDR it never ran at all and the manifest reported the strip
    // unreachable while it was answering in 20 ms. Invisible on the laptop, which runs HyperHDR; found
    // on the hub, which does not.
    a.wled_reachable = crate::integration::wled::Wled::new().addressable().await;

    let Ok(Ok(mut sock)) = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        tokio::net::TcpStream::connect("127.0.0.1:19444"),
    )
    .await
    else {
        return a;
    };

    if sock.write_all(b"{\"command\":\"serverinfo\"}\n").await.is_err() {
        return a;
    }
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let Ok(Ok(n)) = tokio::time::timeout_at(deadline, sock.read(&mut chunk)).await else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.contains(&b'\n') {
            break;
        }
    }

    let Some(line) = buf.split(|b| *b == b'\n').next() else { return a };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else { return a };
    if v["success"].as_bool() != Some(true) {
        a.needs_auth = true;
        return a;
    }
    a.hyperhdr_reachable = true;
    if let Some(prios) = v["info"]["priorities"].as_array() {
        a.grabber_priority = prios
            .iter()
            .find(|p| p["componentId"].as_str() == Some("SYSTEMGRABBER"))
            .and_then(|p| p["priority"].as_i64())
            .map(|n| n as i32);
    }
    a
}
