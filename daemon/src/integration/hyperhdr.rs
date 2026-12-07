//! HyperHDR client — T14, PROJECT_PLAN §1.8.
//!
//! Ported from `tools/hyperhdr.py`, which is the reference and was verified against the
//! running instance on 2026-08-14.
//!
//! ## Why everything goes through HyperHDR
//!
//! WLED's own HTTP API is **effectively unavailable while HyperHDR is streaming to it**. Confirmed
//! by controlled A/B on the real device (18 Aug 2026): 0 of 15 requests answered while streaming,
//! 14 of 15 the moment it stopped, with 83% versus 0% ping loss. Fifty realtime packets per second
//! starve the ESP32-C3's web server.
//!
//! And even when it does answer, a direct write is futile: with WLED's `lor = 0` the realtime
//! stream decides what the strip shows, so the write is stored and invisible.
//!
//! Both reasons point the same way, which is why this module exists (the project's existing
//! `WledApi.kt` already
//! carries a `lor` workaround for the same thing). HyperHDR owns the device. Talking to
//! WLED directly behind its back is the one thing guaranteed not to work.
//!
//! ## The priority model, which is the whole trick
//!
//! **Lower number = higher precedence.** The screen grabber sits at 245. Injecting at any
//! priority below 245 overrides it; the grabber reports `visible: false` but stays
//! `active: true`, and *clearing our priority restores it automatically*.
//!
//! That last part is why this module has no save/restore logic and must not grow any:
//! there is no state to preserve. An implementation that read the current colour and put
//! it back would fight the grabber and lose. Set, then clear.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const HOST: &str = "127.0.0.1";
const PORT: u16 = 19444;
/// Where the screen grabber lives. Documented as a constant so the relationship between it
/// and `DEFAULT_PRIORITY` is visible rather than folded into a magic number.
pub const GRABBER_PRIORITY: i32 = 245;
/// Comfortably above the grabber, and well clear of it so an off-by-one cannot tie.
pub const DEFAULT_PRIORITY: i32 = 100;
/// Notifications sit *above* ambient effects so a message blip is not lost under a profile.
pub const NOTIFY_PRIORITY: i32 = 60;
const ORIGIN: &str = "Orbit";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub reachable: bool,
    /// Empty when unreachable; the reason then says why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grabber_visible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub our_priority_active: Option<bool>,
    #[serde(default)]
    pub priorities: Vec<serde_json::Value>,
    #[serde(default)]
    pub effects: Vec<String>,
}

pub struct HyperHdr {
    host: String,
    port: u16,
}

impl Default for HyperHdr {
    fn default() -> Self {
        Self { host: HOST.to_string(), port: PORT }
    }
}

impl HyperHdr {
    /// One request, one line-delimited JSON response.
    ///
    /// A fresh connection per call. HyperHDR is on loopback and this is not a hot path —
    /// the alternative is holding a socket open across a HyperHDR restart and discovering
    /// it is dead at the worst moment.
    async fn call(&self, cmd: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        let name = cmd
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_string();
        let addr = format!("{}:{}", self.host, self.port);
        let fut = async {
            let mut stream = TcpStream::connect(&addr).await.map_err(|e| {
                anyhow::anyhow!(
                    "cannot reach HyperHDR at {addr} ({e}). \
                     Is the hyperhdr process running? `systemctl status hyperhdr` \
                     or check RECON §6.3."
                )
            })?;
            let mut line = serde_json::to_string(&cmd)?;
            line.push('\n');
            stream.write_all(line.as_bytes()).await?;
            stream.flush().await?;

            let mut reader = BufReader::new(stream);
            let mut reply = String::new();
            reader.read_line(&mut reply).await?;
            if reply.trim().is_empty() {
                anyhow::bail!("HyperHDR gave an empty reply to {name}");
            }
            let v: serde_json::Value = serde_json::from_str(reply.trim())?;
            if !v.get("success").and_then(|s| s.as_bool()).unwrap_or(false) {
                anyhow::bail!(
                    "HyperHDR rejected {name}: {}",
                    v.get("error").and_then(|e| e.as_str()).unwrap_or("no reason given")
                );
            }
            Ok(v)
        };
        match tokio::time::timeout(std::time::Duration::from_secs(6), fut).await {
            Ok(r) => r,
            Err(_) => anyhow::bail!("HyperHDR did not answer {name} within 6s"),
        }
    }

    pub async fn status(&self) -> Status {
        match self.call(serde_json::json!({"command": "serverinfo"})).await {
            Err(e) => Status {
                reachable: false,
                reason: Some(e.to_string()),
                grabber_visible: None,
                our_priority_active: None,
                priorities: Vec::new(),
                effects: Vec::new(),
            },
            Ok(v) => {
                let info = &v["info"];
                let prios = info["priorities"].as_array().cloned().unwrap_or_default();
                let grabber = prios
                    .iter()
                    .find(|p| p["priority"].as_i64() == Some(GRABBER_PRIORITY as i64))
                    .and_then(|p| p["visible"].as_bool());
                let ours = prios.iter().any(|p| {
                    p["origin"].as_str().is_some_and(|o| o.contains(ORIGIN))
                });
                let effects = info["effects"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|e| e["name"].as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                Status {
                    reachable: true,
                    reason: None,
                    grabber_visible: grabber,
                    our_priority_active: Some(ours),
                    priorities: prios,
                    effects,
                }
            }
        }
    }

    /// Solid colour. `duration` in ms makes HyperHDR clear it for us, which is what a
    /// notification blip wants — no timer on our side that could be lost to a restart.
    pub async fn set_color(
        &self,
        rgb: [u8; 3],
        priority: i32,
        duration_ms: Option<u32>,
    ) -> anyhow::Result<()> {
        let mut cmd = serde_json::json!({
            "command": "color",
            "color": [rgb[0], rgb[1], rgb[2]],
            "priority": priority,
            "origin": ORIGIN,
        });
        if let Some(d) = duration_ms {
            cmd["duration"] = serde_json::json!(d);
        }
        self.call(cmd).await.map(|_| ())
    }

    pub async fn set_effect(&self, name: &str, priority: i32) -> anyhow::Result<()> {
        self.call(serde_json::json!({
            "command": "effect",
            "effect": {"name": name},
            "priority": priority,
            "origin": ORIGIN,
        }))
        .await
        .map(|_| ())
    }

    /// Release our priority. This is what hands control back to the grabber; there is
    /// nothing else to restore.
    pub async fn clear(&self, priority: i32) -> anyhow::Result<()> {
        self.call(serde_json::json!({
            "command": "clear", "priority": priority,
        }))
        .await
        .map(|_| ())
    }

    pub async fn clear_all_ours(&self) -> anyhow::Result<()> {
        for p in [NOTIFY_PRIORITY, DEFAULT_PRIORITY] {
            let _ = self.clear(p).await;
        }
        Ok(())
    }

    /// Open a persistent connection for streaming colour updates.
    ///
    /// `call()` opens a fresh socket per command, which is right for the occasional colour or
    /// effect and wrong for ambient audio at 25 updates/second: HyperHDR logs every connect and
    /// disconnect, so that pattern would bury its own log in "New connection / Connection closed"
    /// and waste a syscall pair per frame.
    ///
    /// Replies are deliberately not read. HyperHDR answers each command, but a streamer that
    /// waited for a reply would serialise the whole pipeline behind its slowest response, and there
    /// is nothing useful to do with "ok" 25 times a second. Errors surface as a failed write on a
    /// later frame, which is what actually matters.
    pub async fn open_stream(&self) -> anyhow::Result<Stream> {
        let addr = format!("{}:{}", self.host, self.port);
        let stream = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            TcpStream::connect(&addr),
        )
        .await
        .map_err(|_| anyhow::anyhow!("timed out connecting to HyperHDR at {addr}"))??;
        stream.set_nodelay(true)?;
        Ok(Stream { inner: stream, priority: DEFAULT_PRIORITY })
    }

    /// A short blip for a notification, then automatic release.
    ///
    /// Duration is handed to HyperHDR rather than timed here on purpose: a daemon restart
    /// mid-blip would otherwise leave the lights stuck on a notification colour, and the
    /// user would have no idea why.
    pub async fn flash(&self, rgb: [u8; 3], ms: u32) -> anyhow::Result<()> {
        self.set_color(rgb, NOTIFY_PRIORITY, Some(ms)).await
    }

    /// Prove override *and* release without leaving anything behind.
    ///
    /// Safe to run repeatedly: it touches only HyperHDR priorities, never the ESP, and it
    /// always clears what it set — including on the failure paths, which is the part worth
    /// getting right.
    pub async fn self_test(&self) -> String {
        let before = self.status().await;
        if !before.reachable {
            return format!("FAIL — {}", before.reason.unwrap_or_default());
        }
        if let Err(e) = self.set_color([0, 0, 255], DEFAULT_PRIORITY, None).await {
            return format!("FAIL — could not set a colour: {e}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let during = self.status().await;
        let overrode = during.grabber_visible == Some(false);

        if let Err(e) = self.clear(DEFAULT_PRIORITY).await {
            return format!(
                "FAIL — set worked but clear did not: {e}. The lights may be stuck on \
                 blue; run `orbitctl light clear`."
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let after = self.status().await;
        let restored = after.grabber_visible != Some(false);

        match (overrode, restored) {
            (true, true) => "PASS — overrode the grabber at 100 and released it cleanly".into(),
            (true, false) => "PARTIAL — override worked, but the grabber did not become \
                              visible again. Check for another client holding a priority."
                .into(),
            (false, _) => format!(
                "PARTIAL — clear worked, but the grabber never reported visible:false. \
                 Is a screen grabber actually running? priorities: {}",
                serde_json::to_string(&during.priorities).unwrap_or_default()
            ),
        }
    }
}

/// A held connection for streaming colour updates. Dropping it closes the socket, which makes
/// HyperHDR drop our priority and hand the strip back to the screen grabber — the same automatic
/// restore that `clear()` relies on, with nothing to remember.
pub struct Stream {
    inner: TcpStream,
    priority: i32,
}

impl Stream {
    /// Push one colour. Returns false once HyperHDR has gone away.
    pub async fn set(&mut self, rgb: [u8; 3]) -> bool {
        // A duration is attached on purpose. If this process dies mid-stream without closing the
        // socket cleanly, HyperHDR would otherwise hold the last frame forever and the strip would
        // freeze on whatever colour the music happened to be. Two seconds is long enough that a
        // 25 Hz stream never lapses and short enough that a crash self-heals.
        let line = format!(
            r#"{{"command":"color","color":[{},{},{}],"priority":{},"origin":"{}","duration":2000}}"#,
            rgb[0], rgb[1], rgb[2], self.priority, ORIGIN
        );
        if self.inner.write_all(line.as_bytes()).await.is_err() {
            return false;
        }
        if self.inner.write_all(b"\n").await.is_err() {
            return false;
        }
        self.inner.flush().await.is_ok()
    }

    /// Drop our priority so whatever HyperHDR was doing before resumes.
    ///
    /// Used when the audio has gone quiet: holding the strip at black would override the screen
    /// grabber and switch the bias lighting off, which is worse than simply standing aside. Sending
    /// nothing would also work, since every frame carries a two-second duration, but clearing makes
    /// the handback immediate instead of leaving the last colour up for up to two seconds.
    pub async fn release(&mut self) -> bool {
        let line = format!(
            r#"{{"command":"clear","priority":{}}}"#,
            self.priority
        );
        if self.inner.write_all(line.as_bytes()).await.is_err() {
            return false;
        }
        if self.inner.write_all(b"\n").await.is_err() {
            return false;
        }
        self.inner.flush().await.is_ok()
    }

    /// Push a different colour to each half of the strip.
    ///
    /// HyperHDR's `color` command can only set the whole strip, so per-half output goes through
    /// `image`: HyperHDR maps each LED's configured area onto the image it is given, and this strip
    /// is a full perimeter (99 LEDs, 49 left of centre and 50 right), so a left-half/right-half
    /// image lands as a left-half/right-half strip.
    ///
    /// Returns false once HyperHDR has gone away.
    pub async fn set_halves(&mut self, left: [u8; 3], right: [u8; 3]) -> bool {
        let png = bmp_halves(left, right);
        let line = format!(
            r#"{{"command":"image","imagedata":"{}","imagewidth":{},"imageheight":{},"priority":{},"origin":"{}","duration":2000,"format":"auto"}}"#,
            base64::engine::general_purpose::STANDARD.encode(&png),
            SPLIT_W,
            SPLIT_H,
            self.priority,
            ORIGIN
        );
        if self.inner.write_all(line.as_bytes()).await.is_err() {
            return false;
        }
        if self.inner.write_all(b"\n").await.is_err() {
            return false;
        }
        self.inner.flush().await.is_ok()
    }
}

/// Size of the split image sent to HyperHDR.
///
/// Chosen by measurement, not taste. HyperHDR rescales whatever image it is handed, and at small
/// widths the rescale bleeds the two halves into each other — sending green|magenta and reading the
/// LED values back gave a clean split at 8 px wide and above, a smeared left half at 4 px
/// (`(22,233,22)` instead of `(0,255,0)`), and at 2x1 a *silently ignored* frame: the command
/// returned `success: true` while the LEDs went on showing the screen grabber.
///
/// That last case is the dangerous one, so this sits well clear of the edge. 32x8 is still only 768
/// bytes of pixel data, which is nothing at 25 Hz on loopback.
const SPLIT_W: usize = 32;
const SPLIT_H: usize = 8;

/// A 24-bit BMP with the left half one colour and the right half another.
///
/// BMP rather than PNG because it needs no encoder: the header is fixed and the pixel data is raw,
/// so this is ~20 lines instead of a new dependency, and §1.2a asks a dependency to earn its place.
/// Verified that HyperHDR accepts it — it loads the image with Qt, which reads BMP natively.
fn bmp_halves(left: [u8; 3], right: [u8; 3]) -> Vec<u8> {
    let row_bytes = SPLIT_W * 3;
    // BMP rows are padded to a 4-byte boundary. With width 32 the padding is zero, but the
    // arithmetic stays so that changing SPLIT_W cannot silently corrupt the image.
    let pad = (4 - row_bytes % 4) % 4;
    let stride = row_bytes + pad;
    let pixel_bytes = stride * SPLIT_H;
    let offset: u32 = 14 + 40;

    let mut out = Vec::with_capacity(offset as usize + pixel_bytes);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(offset + pixel_bytes as u32).to_le_bytes()); // file size
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&offset.to_le_bytes()); // pixel data offset

    out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER size
    out.extend_from_slice(&(SPLIT_W as i32).to_le_bytes());
    out.extend_from_slice(&(SPLIT_H as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB, no compression
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 DPI, ignored but conventional
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // palette colours
    out.extend_from_slice(&0u32.to_le_bytes()); // important colours

    // Every row is identical, so build one and repeat it. BMP stores rows bottom-up; with identical
    // rows that is invisible here, but it is worth not pretending otherwise.
    let mut row = Vec::with_capacity(stride);
    for x in 0..SPLIT_W {
        let c = if x < SPLIT_W / 2 { left } else { right };
        row.push(c[2]); // BMP is BGR
        row.push(c[1]);
        row.push(c[0]);
    }
    row.resize(stride, 0);
    for _ in 0..SPLIT_H {
        out.extend_from_slice(&row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmp_header_and_size_are_consistent() {
        let b = bmp_halves([1, 2, 3], [4, 5, 6]);
        assert_eq!(&b[0..2], b"BM");
        let declared = u32::from_le_bytes([b[2], b[3], b[4], b[5]]) as usize;
        assert_eq!(declared, b.len(), "declared file size must match the real length");
        let offset = u32::from_le_bytes([b[10], b[11], b[12], b[13]]) as usize;
        assert_eq!(offset, 54);
        assert_eq!(b.len(), 54 + SPLIT_W * 3 * SPLIT_H);
    }

    #[test]
    fn halves_carry_the_right_colours_in_bgr() {
        let b = bmp_halves([10, 20, 30], [40, 50, 60]);
        let px = &b[54..];
        // First pixel of a row is in the left half, last pixel is in the right half.
        assert_eq!(&px[0..3], &[30, 20, 10], "left half, stored BGR");
        let last = (SPLIT_W - 1) * 3;
        assert_eq!(&px[last..last + 3], &[60, 50, 40], "right half, stored BGR");
        // And the boundary is exactly in the middle.
        let mid = (SPLIT_W / 2) * 3;
        assert_eq!(&px[mid..mid + 3], &[60, 50, 40], "first pixel past centre is the right colour");
        let before = (SPLIT_W / 2 - 1) * 3;
        assert_eq!(&px[before..before + 3], &[30, 20, 10], "last pixel before centre is the left colour");
    }
}
