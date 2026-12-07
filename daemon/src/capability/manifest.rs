//! The capability manifest — Orbit's wire format for "what does this machine
//! actually have".
//!
//! PROJECT_PLAN §3: features declare requirements against this, and the UI shows
//! Available / Unavailable-with-reason / Degraded. The reason strings matter as
//! much as the booleans: "Requires a gyroscope. This device does not have one."
//! is a documented capability of the software, not a mystery.
//!
//! Everything here is *probed at runtime*, never inferred from a version number.

use serde::{Deserialize, Serialize};

/// Why a capability is unavailable, in words a user can act on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Availability {
    /// Works now.
    Available,
    /// Works, with a named limitation.
    Degraded { reason: String },
    /// Does not work here, and why.
    Unavailable { reason: String },
}

impl Availability {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable { reason: reason.into() }
    }
    pub fn degraded(reason: impl Into<String>) -> Self {
        Self::Degraded { reason: reason.into() }
    }
    pub fn is_usable(&self) -> bool {
        !matches!(self, Self::Unavailable { .. })
    }
}

/// Kernel lockdown mode. Determines whether out-of-tree modules load at all,
/// which is the difference between phone-as-webcam working and silently not.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum Lockdown {
    None,
    Integrity,
    Confidentiality,
    Unknown,
}

/// Virtual camera (phone-as-webcam) support.
///
/// Phase 0 history worth encoding: this was blocked by Secure Boot rejecting the
/// locally-signed akmods module (`Key was rejected by service`). It works only
/// because Secure Boot is currently disabled. If Secure Boot is ever re-enabled
/// the module stops loading — so we report *why*, not just yes/no.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualCamera {
    pub state: Availability,
    /// Absolute path, e.g. `/dev/video9`. Pinned via `video_nr=9` because the
    /// loopback otherwise grabs `/dev/video0` and hijacks the real webcam.
    /// There is no `/dev/v4l/by-id/` symlink — it is a platform device.
    pub device: Option<String>,
    pub module_loaded: bool,
    pub lockdown: Lockdown,
}

/// Hardware video codec support, per direction. H.264 is the only codec with
/// hardware encode *and* decode on both laptop and phone (§1.7).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CodecMatrix {
    pub h264_decode: bool,
    pub h264_encode: bool,
    /// `VAEntrypointEncSliceLP` — low-power VDEnc. Materially lower latency and
    /// CPU than the full pipeline; the right choice for laptop→phone.
    pub h264_encode_lowpower: bool,
    pub hevc_decode: bool,
    pub hevc_encode: bool,
    pub av1_decode: bool,
    pub av1_encode: bool,
    pub vp9_decode: bool,
}

impl CodecMatrix {
    /// The codec both ends must agree on. Returns None if there is no common
    /// hardware path, which would mean falling back to software encode.
    pub fn preferred_with(&self, peer: &CodecMatrix) -> Option<&'static str> {
        if self.h264_encode && peer.h264_decode {
            Some("h264")
        } else if self.hevc_encode && peer.hevc_decode {
            Some("hevc")
        } else {
            None
        }
    }
}

/// Mutter's private interfaces. Version-pinned deliberately: these are not
/// stable API and can change between GNOME releases (§1.5, §1.6).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Compositor {
    pub screencast_version: Option<i32>,
    pub remote_desktop_version: Option<i32>,
    /// Bitmask: 1 = KEYBOARD, 2 = POINTER, 4 = TOUCHSCREEN.
    pub remote_desktop_device_types: Option<u32>,
    /// `RecordVirtual` — the phone-as-second-monitor path. evdi is not needed.
    pub virtual_monitor: bool,
    /// Connector names, e.g. ["eDP-1", "HDMI-1"]. Multi-monitor is real here, so
    /// the indicator needs a defined home and RecordMonitor needs a connector.
    pub monitors: Vec<String>,
}

impl Compositor {
    pub fn has_keyboard(&self) -> bool {
        self.remote_desktop_device_types.is_some_and(|t| t & 1 != 0)
    }
    pub fn has_pointer(&self) -> bool {
        self.remote_desktop_device_types.is_some_and(|t| t & 2 != 0)
    }
    pub fn has_touchscreen(&self) -> bool {
        self.remote_desktop_device_types.is_some_and(|t| t & 4 != 0)
    }
}

/// GStreamer elements needed for the media pipeline (§1.2a). Probed rather than
/// assumed because VA element naming has churned across GStreamer versions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaPipeline {
    pub pipewiresrc: bool,
    pub vapostproc: bool,
    pub vah264lpenc: bool,
    pub vah264dec: bool,
    pub vah265enc: bool,
    pub gstreamer_version: Option<String>,
}

impl MediaPipeline {
    /// Everything needed for laptop→phone mirroring.
    pub fn can_encode_screen(&self) -> bool {
        self.pipewiresrc && self.vapostproc && (self.vah264lpenc)
    }
}

/// Ambient lighting via HyperHDR (§1.8). Never WLED directly — its HTTP API
/// hangs while HyperHDR streams to it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AmbientLight {
    pub hyperhdr_reachable: bool,
    /// The LED strip answering directly, without HyperHDR in the middle.
    ///
    /// Added because reporting only HyperHDR made the limitations list lie: this installation drives WLED
    /// over its realtime UDP protocol and ambient lighting works, while the manifest went on saying it was
    /// unavailable because the daemon it no longer needs was not running.
    #[serde(default)]
    pub wled_reachable: bool,
    /// Priority of the screen grabber, typically 245. We inject *below* this
    /// number to override, and clearing restores it automatically.
    pub grabber_priority: Option<i32>,
    pub needs_auth: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AudioCapabilities {
    /// Laptop as a Bluetooth speaker. Adapter must advertise Audio Sink (0x110b).
    pub a2dp_sink: bool,
    pub snd_aloop_available: bool,
}

/// The full laptop-side manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaptopManifest {
    pub hostname: String,
    pub kernel: String,
    pub lockdown: Lockdown,
    pub session_type: String,
    pub compositor: Compositor,
    pub codecs: CodecMatrix,
    pub media: MediaPipeline,
    pub virtual_camera: VirtualCamera,
    pub audio: AudioCapabilities,
    pub ambient: AmbientLight,
    /// Clipboard via Meta.Selection lives in the Shell extension, not here —
    /// the API only exists inside gnome-shell (§1.1). True once the extension
    /// has registered itself over D-Bus.
    pub clipboard_bridge_connected: bool,
}

impl LaptopManifest {
    /// Human-readable summary of anything that is not fully available, so the
    /// daemon can log it once at startup and the UI can show it.
    pub fn limitations(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Availability::Unavailable { reason } = &self.virtual_camera.state {
            out.push(format!("phone-as-webcam: {reason}"));
        }
        if let Availability::Degraded { reason } = &self.virtual_camera.state {
            out.push(format!("phone-as-webcam (degraded): {reason}"));
        }
        if !self.compositor.virtual_monitor {
            out.push("phone-as-second-monitor: Mutter RecordVirtual not available".into());
        }
        if !self.media.can_encode_screen() {
            out.push("screen mirroring: GStreamer VA-API pipeline incomplete".into());
        }
        if !self.codecs.h264_encode {
            out.push("screen mirroring: no hardware H.264 encode".into());
        }
        if !self.audio.a2dp_sink {
            out.push("laptop-as-Bluetooth-speaker: A2DP sink not registered".into());
        }
        // Either backend is enough. Naming both, and what was tried, because "ambient lighting is
        // unavailable" without saying which route failed sends people to the wrong place — as it did when
        // this checked HyperHDR alone and the strip was working perfectly over UDP.
        if !self.ambient.hyperhdr_reachable && !self.ambient.wled_reachable {
            out.push(
                "ambient lighting: no LED backend answered — HyperHDR is not on 127.0.0.1:19444 and the \
                 strip did not resolve directly (ORBIT_WLED overrides the host)"
                    .into(),
            );
        }
        if !self.clipboard_bridge_connected {
            out.push("clipboard: Shell extension not connected (Meta.Selection needs it)".into());
        }
        out
    }
}
