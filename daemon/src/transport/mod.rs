//! Transport abstraction and link-quality gating — PROJECT_PLAN §2.
//!
//! The central lesson from Phase 0: **do not hardcode "mirroring requires USB".**
//! Measure every available path continuously and let each feature declare its own
//! minimum. Then a 5 GHz AP appearing on the desk enables Wi-Fi mirroring with no
//! code change, and a degraded link disables the right features for the right
//! stated reason rather than half-working.
//!
//! The second lesson, added in Phase 0's review: **video and input fail on
//! different axes.** Mirroring is bandwidth-bound and tolerates buffering; virtual
//! input is jitter-bound and buffering *is* the defect. One "link is good" boolean
//! would enable typing over a link that is fine for video and awful for input.

pub mod probe;
pub mod usb;

use serde::{Deserialize, Serialize};

/// Which physical path this is. Ordered worst-to-best by measured quality so
/// `max()` picks the best available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TransportKind {
    /// No path at all.
    None,
    /// Ordinary LAN/Wi-Fi. Control plane only at the quality measured here.
    Wifi,
    /// Wired LAN. Fine for control, and for bulk if the phone were on it.
    Ethernet,
    /// The laptop hosting a 5 GHz AP the phone joins. Capable per §9a.3, untested.
    LaptopAp,
    /// USB tethering (RNDIS/NCM). Measured best by a wide margin.
    UsbTethering,
    /// The USB cable, reached through an `adb reverse` tunnel rather than a network interface.
    ///
    /// Ranked just below real tethering because it carries the same cable but goes through `adbd`
    /// rather than a kernel network device. Ranked well above Wi-Fi for a measured reason: on
    /// 2026-09-07 the phone was associated at **2417 MHz, 72 Mbps, -73 dBm** — 2.4 GHz, and the
    /// explanation for a long run of slow transfers previously blamed on firmware and encoding.
    ///
    /// Unlike every other kind, this one is not discovered from the interface list: it exists only while
    /// a tunnel is up, and the address it advertises is the *peer's* loopback. See
    /// [`crate::transport::usb`].
    UsbCable,
}

impl TransportKind {
    /// How much this path is worth, higher being better. Used to advertise our addresses best-first.
    ///
    /// Ordering by *kind* rather than by a live measurement on purpose. The announcement goes out every
    /// five seconds while nothing is connected, and probing every interface that often to re-derive an
    /// answer that does not change would be wasteful. The ranking matches what was measured anyway:
    /// USB tethering ran 0.73 ms against Wi-Fi's 3.25 ms on the same pair of devices, at 158/248 Mbps.
    pub fn preference(&self) -> u8 {
        match self {
            Self::UsbTethering => 5,
            Self::UsbCable => 4,
            Self::LaptopAp => 3,
            Self::Ethernet => 2,
            Self::Wifi => 1,
            Self::None => 0,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Wifi => "Wi-Fi",
            Self::Ethernet => "ethernet",
            Self::LaptopAp => "laptop-as-AP",
            Self::UsbTethering => "USB tethering",
            Self::UsbCable => "USB cable",
        }
    }
}

/// A measurement of one path at one moment. All fields are measured, never
/// assumed — `bandwidth_mbps` is `None` until an actual transfer has happened,
/// because estimating it from RTT is guesswork.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkQuality {
    pub kind: TransportKind,
    pub interface: String,
    pub peer: String,
    /// Mean round-trip time. `None` when it could not be measured at all — which
    /// is different from "very high". Total loss yields no RTT line from ping, and
    /// reporting f64::MAX there produced garbage output.
    pub rtt_ms: Option<f64>,
    /// Mean deviation of RTT — this is what makes input feel detached, not the mean.
    pub jitter_ms: Option<f64>,
    pub loss_pct: f64,
    /// Only populated by an explicit throughput test; `None` means "not measured",
    /// which is different from "slow".
    pub bandwidth_mbps: Option<f64>,
    /// Unix seconds. Stale measurements should not gate features silently.
    pub measured_at: u64,
}

impl LinkQuality {
    pub fn age_secs(&self, now: u64) -> u64 {
        now.saturating_sub(self.measured_at)
    }
}

/// What a feature needs from the link. `None` means "don't care about this axis".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkRequirement {
    pub name: &'static str,
    pub min_bandwidth_mbps: Option<f64>,
    pub max_rtt_ms: Option<f64>,
    pub max_jitter_ms: Option<f64>,
    pub max_loss_pct: Option<f64>,
    /// Why these numbers, in words, so a refusal can explain itself.
    pub rationale: &'static str,
}

/// The verdict for one feature against one link.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LinkVerdict {
    Ok,
    /// Which axis failed, with the measured value and the threshold.
    Insufficient { reason: String },
    /// Nothing measured yet.
    Unknown,
}

impl LinkRequirement {
    /// Evaluate against a measurement. Bandwidth is only judged when it has
    /// actually been measured — an unmeasured link is not a failing link.
    pub fn evaluate(&self, q: Option<&LinkQuality>) -> LinkVerdict {
        let Some(q) = q else { return LinkVerdict::Unknown };

        if let (Some(min), Some(bw)) = (self.min_bandwidth_mbps, q.bandwidth_mbps) {
            if bw < min {
                return LinkVerdict::Insufficient {
                    reason: format!(
                        "{} needs {:.0} Mbps, {} measured {:.1} Mbps",
                        self.name, min, q.kind.label(), bw
                    ),
                };
            }
        }
        if let Some(max) = self.max_rtt_ms {
            let Some(rtt) = q.rtt_ms else {
                return LinkVerdict::Insufficient {
                    reason: format!(
                        "{} needs RTT under {:.0} ms; {} did not respond ({:.0}% loss)",
                        self.name, max, q.kind.label(), q.loss_pct
                    ),
                };
            };
            if rtt > max {
                return LinkVerdict::Insufficient {
                    reason: format!(
                        "{} needs RTT under {:.0} ms, {} measured {:.1} ms",
                        self.name, max, q.kind.label(), rtt
                    ),
                };
            }
        }
        if let Some(max) = self.max_jitter_ms {
            let Some(jit) = q.jitter_ms else {
                return LinkVerdict::Insufficient {
                    reason: format!(
                        "{} needs jitter under {:.0} ms; {} did not respond ({:.0}% loss)",
                        self.name, max, q.kind.label(), q.loss_pct
                    ),
                };
            };
            if jit > max {
                return LinkVerdict::Insufficient {
                    reason: format!(
                        "{} needs jitter under {:.0} ms, {} measured {:.1} ms",
                        self.name, max, q.kind.label(), jit
                    ),
                };
            }
        }
        if let Some(max) = self.max_loss_pct {
            if q.loss_pct > max {
                return LinkVerdict::Insufficient {
                    reason: format!(
                        "{} needs under {:.1}% loss, {} measured {:.1}%",
                        self.name, max, q.kind.label(), q.loss_pct
                    ),
                };
            }
        }
        LinkVerdict::Ok
    }
}

// ── The thresholds themselves ────────────────────────────────────────────────
//
// Derived from Phase 0 measurements, not from intuition:
//   Wi-Fi 2.4 GHz : 13 Mbps,  237 ms RTT, 0.14–260 ms jitter, 3.3% loss
//   USB tethering : 158/248 Mbps, 0.63–0.77 ms RTT, 0.13 ms jitter, 0% loss
//
// The gap is so wide that the thresholds below cleanly separate them, which is
// exactly what we want: USB passes everything, current Wi-Fi passes control only.

/// 720×1600 H.264 at watchable quality. Bandwidth-bound; a jitter buffer absorbs
/// variation, so the jitter allowance is generous.
pub const MIRRORING: LinkRequirement = LinkRequirement {
    name: "screen mirroring",
    min_bandwidth_mbps: Some(8.0),
    max_rtt_ms: Some(150.0),
    max_jitter_ms: Some(30.0),
    max_loss_pct: Some(2.0),
    rationale: "720x1600 H.264 needs ~8 Mbps sustained. Buffering hides jitter, so \
                the jitter bound is loose; sustained loss is what breaks it.",
};

/// Virtual keyboard/pointer. Jitter-bound: buffering to smooth jitter is exactly
/// the thing that makes input feel detached from your hand.
pub const VIRTUAL_INPUT: LinkRequirement = LinkRequirement {
    name: "virtual input",
    min_bandwidth_mbps: None, // trivial payload
    max_rtt_ms: Some(50.0),
    max_jitter_ms: Some(10.0),
    max_loss_pct: Some(1.0),
    rationale: "Input must feel attached to your hand. Past ~50 ms it does not, and \
                buffering cannot help because the delay *is* the defect.",
};

/// Phone-as-webcam frames.
pub const WEBCAM: LinkRequirement = LinkRequirement {
    name: "phone-as-webcam",
    min_bandwidth_mbps: Some(6.0),
    max_rtt_ms: Some(200.0),
    max_jitter_ms: Some(50.0),
    max_loss_pct: Some(2.0),
    rationale: "720p H.264 needs ~6 Mbps. Video calls already tolerate latency, so \
                only sustained throughput really matters.",
};

/// Clipboard, notifications, media metadata, battery, automation calls.
/// Deliberately permissive — this is what makes current Wi-Fi still useful.
pub const CONTROL_PLANE: LinkRequirement = LinkRequirement {
    name: "control plane",
    min_bandwidth_mbps: None,
    max_rtt_ms: Some(2000.0),
    max_jitter_ms: None,
    max_loss_pct: Some(20.0),
    rationale: "Small, bursty, retryable payloads. Works fine on the 237 ms / 3.3% \
                loss Wi-Fi that cannot carry video at all.",
};

/// Audio band energies to the Orbit Node at ~60 fps (ORBIT.md §6.4 source mode).
/// A few dozen bytes per frame, but it must arrive steadily or the lighting stutters.
pub const AMBIENT_AUDIO: LinkRequirement = LinkRequirement {
    name: "ambient audio sync",
    min_bandwidth_mbps: Some(0.1),
    max_rtt_ms: Some(100.0),
    max_jitter_ms: Some(25.0),
    max_loss_pct: Some(5.0),
    rationale: "Tiny payload at 60 fps. Steadiness matters more than throughput — \
                irregular arrival shows up directly as visible stutter.",
};

/// Uncompressed PCM in either direction: the phone's audio on the laptop, or the laptop's on the
/// phone. Jitter-bound rather than bandwidth-bound, which is unusual for a media stream.
pub const PHONE_SPEAKER: LinkRequirement = LinkRequirement {
    name: "phone as a speaker",
    // 48 kHz x 2 x 16-bit is 1.536 Mbps. 2 Mbps leaves headroom for the framing and for TCP
    // retransmitting a lost segment without the receiver running dry.
    min_bandwidth_mbps: Some(2.0),
    // One-way listening, so absolute delay matters far less than it does for input — nothing is
    // waiting on a round trip. This bound exists to catch a link that is barely working at all.
    max_rtt_ms: Some(300.0),
    // The number the receiver's buffer is sized against: the phone holds ~60 ms of audio, so
    // arrival later than that by more than the buffer is an audible gap, not a smoothed-over one.
    max_jitter_ms: Some(60.0),
    max_loss_pct: Some(5.0),
    rationale: "1.536 Mbps of uncompressed PCM. Steadiness is what matters: the receiver holds \
                about 60 ms, so a late frame is a click rather than a slower stream. Loss is \
                tolerable because TCP recovers it inside that buffer at these rates.",
};

pub const ALL_REQUIREMENTS: &[&LinkRequirement] = &[
    &CONTROL_PLANE,
    &AMBIENT_AUDIO,
    &PHONE_SPEAKER,
    &WEBCAM,
    &MIRRORING,
    &VIRTUAL_INPUT,
];
