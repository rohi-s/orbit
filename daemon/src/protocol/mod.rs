//! The Orbit device protocol — PROJECT_PLAN §1.3 (as reversed) and §2.2.
//!
//! Shape borrowed from KDE Connect because it was validated against the real
//! implementation and works: UDP announce → TCP connect-back → TLS (roles inverted,
//! the announcer is the TLS *server*) → newline-delimited JSON.
//!
//! What is deliberately *ours* rather than theirs:
//!
//! * **The identity packet carries the whole capability manifest**, not a flat list
//!   of capability strings. §3.1 wants structured probing results — panel type,
//!   codec matrix with max resolutions, sensor list, camera hardware level — and a
//!   list of `kdeconnect.mpris`-style strings cannot express any of that.
//! * **Port 5290**, not 1716, so GSConnect can keep running.
//! * **Trust on first pair, then pinned.** No CA exists, so the peer certificate
//!   fingerprint is recorded at pairing and required to match thereafter.

pub mod bulk;
pub mod discovery;
pub mod mute;
pub mod session;
pub mod tls;

use serde::{Deserialize, Serialize};

/// UDP discovery and TCP/TLS both live here. Chosen over 1716 specifically so we do
/// not fight GSConnect for a port (§1.3).
pub const PORT: u16 = 5290;

/// Bumped only on a breaking wire change. Both ends refuse to talk across a mismatch
/// rather than half-working, per the "degrade honestly" principle.
pub const PROTOCOL_VERSION: u32 = 1;

/// Every message on the wire. Newline-delimited JSON: one packet per line, so a
/// partial read is always resumable and the stream is greppable while debugging.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Packet {
    /// Sent immediately on connect, both directions.
    Identity(Identity),
    /// Request to pair. The receiver shows a confirmation with the fingerprint.
    PairRequest { fingerprint: String },
    /// Accept or reject a pair request.
    PairResponse { accepted: bool, fingerprint: String },
    /// Liveness. Carries a nonce so RTT can be measured on the real link rather
    /// than inferred from ICMP (§2.3's probe uses ping; this measures the *app* path).
    Ping { nonce: u64 },
    Pong { nonce: u64 },
    /// Open this connection as a **bulk** stream instead of a control session.
    ///
    /// Sent in place of `Identity` as the first line after the TLS handshake. The connection
    /// then switches to the length-prefixed binary framing in [`bulk`] for its lifetime.
    /// Reusing the first line for this negotiation means the handshake, the certificate
    /// pinning and the port are all unchanged — see the module note in `bulk.rs` for why
    /// video cannot ride the control plane.
    BulkOpen {
        /// Who we are. Must already be a pinned peer; a bulk connection is not a place to
        /// establish trust for the first time.
        device_id: String,
        stream: bulk::StreamKind,
        #[serde(default)]
        width: u32,
        #[serde(default)]
        height: u32,
        #[serde(default)]
        fps: u32,
        /// Only meaningful for `mirror-out`. Empty (the default) means **create a new virtual
        /// monitor** — phone-as-second-monitor. A connector name such as `eDP-1` means mirror
        /// that existing screen instead.
        ///
        /// A string rather than an enum because the valid values are whatever connectors this
        /// machine currently has, which is a runtime fact. Validated against the capability
        /// manifest, so a wrong name is refused with the list of real ones rather than
        /// producing a session that never delivers a frame.
        #[serde(default)]
        target: String,
        /// Degrees the laptop should rotate the frames clockwise to make them upright, 0/90/180/270.
        ///
        /// Sent by the phone because only the phone knows both halves of the answer: its camera's
        /// `SENSOR_ORIENTATION` and how the device is currently being held. Applied on the laptop because
        /// rotating pixels costs power, and the phone is the end that runs out of it.
        ///
        /// Defaulted to 0 so an older phone build, which sends no rotation at all, keeps working exactly
        /// as before rather than being refused.
        #[serde(default)]
        rotation: u32,
        /// Only meaningful for `audio-in`: samples per second, per channel.
        ///
        /// A separate field rather than reusing `fps`, because audio has no geometry and packing a
        /// sample rate into a field named `fps` would put 48000 in the `width` column of
        /// `orbitctl streams`. Zero — which is what any older peer sends, since it does not know the
        /// field — means "the default", 48 kHz, so the absence of the field is not a refusal.
        #[serde(default)]
        sample_rate: u32,
        /// Only meaningful for `audio-in`. Zero means the default of 2.
        #[serde(default)]
        channels: u32,
    },
    /// Answer to `BulkOpen`. A rejection always carries a reason (§3.2) — a video stream that
    /// silently fails to start is the least debuggable thing in the system.
    BulkAccept { ok: bool, reason: String },
    /// A plugin-addressed message. `plugin` is the registry id (§4.4), `body` is
    /// whatever that plugin defines. Unknown plugins are ignored with a log line,
    /// never an error — that is what lets the two halves version independently.
    Plugin {
        plugin: String,
        body: serde_json::Value,
    },
}

/// Device identity plus the full capability manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub device_id: String,
    pub device_name: String,
    pub device_type: DeviceType,
    pub protocol_version: u32,
    /// The TCP port the announcer is listening on. Present so discovery does not
    /// have to assume `PORT` — useful when several instances run for testing.
    pub tcp_port: u16,
    /// Structured capabilities. `serde_json::Value` rather than a concrete type so
    /// the laptop and phone can each send their own manifest shape without a shared
    /// schema that would have to change in lockstep.
    pub capabilities: serde_json::Value,
    /// Plugin ids this device can handle.
    pub plugins: Vec<String>,
    /// Every IPv4 address this device is reachable on.
    ///
    /// Needed because a peer connects from exactly one address, so that is all the
    /// other side would otherwise learn. The link probe must be able to measure the
    /// *phone* on each subnet — measuring the Wi-Fi route's gateway instead told us
    /// about the router, not the device. Absent on older peers, hence the default.
    #[serde(default)]
    pub addresses: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceType {
    Laptop,
    Desktop,
    Phone,
    Tablet,
    /// An Orbit Node (ESP32-C3) — lights, mic, encoder. Not a general peer.
    Node,
}

impl Packet {
    /// Serialise to a single wire line, newline included.
    pub fn to_line(&self) -> Result<String, serde_json::Error> {
        Ok(format!("{}\n", serde_json::to_string(self)?))
    }

    pub fn from_line(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line.trim_end())
    }
}

/// A stable per-installation device id.
///
/// Persisted under the state dir rather than derived from the machine-id: a machine
/// id would leak a stable hardware identifier onto the network, and would change
/// meaning if the OS is reinstalled while the pairing is meant to survive.
pub fn device_id() -> std::io::Result<String> {
    let dir = state_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("device_id");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let t = existing.trim();
        if !t.is_empty() {
            return Ok(t.to_string());
        }
    }
    // 32 hex chars from the OS CSPRNG. No uuid crate needed for this.
    let mut buf = [0u8; 16];
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    }
    let id: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(&path, &id)?;
    Ok(id)
}

pub fn state_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local/state")
        })
        .join("orbit")
}

pub fn device_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Orbit".to_string())
}
