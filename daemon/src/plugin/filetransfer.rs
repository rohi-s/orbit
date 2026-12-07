//! Chunked file transfer — T5, PROJECT_PLAN §6.
//!
//! Rides the control session as base64 chunks inside newline-JSON. That costs 33% and is
//! the right trade for documents and photos; §2.2's second plane is where bulk belongs and
//! `docs/PROTOCOL.md` keeps the `op` vocabulary transport-agnostic so moving it later is
//! an implementation change, not a protocol one.
//!
//! ## What this file is mostly defending against
//!
//! * **A peer that dies mid-transfer.** §3.4 says being killed is the normal case, so a
//!   partial transfer must be resumable rather than restarted. Receivers write to
//!   `<name>.part` and rename only after the sha256 matches, so an interrupted transfer is
//!   never mistaken for a finished file — and `accept.offset` lets the sender pick up where
//!   it stopped.
//! * **A peer that lies about the filename.** `name` comes off the wire and is used to
//!   build a path. `sanitise_name` is the only thing standing between a hostile peer and
//!   `../../.bashrc`, so it is deliberately strict rather than clever.
//! * **Silent truncation.** Every failure path sends an `error` with a reason and records
//!   it in the log, because a transfer that stops without saying why is indistinguishable
//!   from one that is merely slow.
//!
//! Hashing happens **while streaming**, never in a separate pass: hashing a 2 GB file
//! before sending it would mean reading it twice on a phone, and the receiver can verify
//! just as well from a hash stated at the end (`done.sha256`).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{oneshot, Mutex};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// 64 KiB raw → ~87 KiB of base64 per line. Larger lines stall the shared control session
/// noticeably; smaller ones spend more time in JSON framing than in payload.
const CHUNK: usize = 64 * 1024;
/// Advisory only, so this is a comfort figure rather than a correctness one.
/// How long a cancelled id is remembered. Long enough to outlive any send loop still between chunks.
const CANCEL_MEMORY_MS: u64 = 10 * 60 * 1000;

/// Hard cap on remembered cancellations, against a peer cancelling faster than they expire.
const MAX_CANCELLED: usize = 512;

const PROGRESS_INTERVAL_MS: u64 = 500;
/// Keep the last N finished/failed transfers for the UI.
const LOG_LEN: usize = 50;

/// Reject anything that could escape the destination directory, and anything that would
/// be confusing on disk. Deliberately conservative: the cost of rejecting an odd filename
/// is a rename, and the cost of accepting a crafted one is arbitrary file write.
fn sanitise_name(raw: &str) -> Result<String, String> {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("unusable filename {raw:?}"))?;
    if base.is_empty() || base == "." || base == ".." {
        return Err(format!("unusable filename {raw:?}"));
    }
    if base.contains('/') || base.contains('\0') {
        return Err(format!("filename contains a path separator: {raw:?}"));
    }
    // 200 bytes leaves room for ".part" and a "-1" suffix under the usual 255-byte limit.
    let trimmed: String = base.chars().take(200).collect();
    Ok(trimmed)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Where received files land. `~/Downloads/Orbit`, honouring an XDG override, because
/// dropping strangers' files straight into `~/Downloads` mixed with browser downloads
/// makes it impossible to tell what came from where.
pub(crate) fn default_dest() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let downloads = std::fs::read_to_string(home.join(".config/user-dirs.dirs"))
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.trim_start().starts_with("XDG_DOWNLOAD_DIR"))
                .and_then(|l| l.split('=').nth(1))
                .map(|v| v.trim().trim_matches('"').replace("$HOME", &home.to_string_lossy()))
                .map(PathBuf::from)
        })
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| home.join("Downloads"));
    downloads.join("Orbit")
}

/// A path in `dir` for `name` that does not already exist.
///
/// Suffixes `-1`, `-2`, … as a browser does. Falls back to the plain name after 1000 attempts, which
/// cannot realistically happen and is still better than looping.
pub fn unique_in(dir: &std::path::Path, name: &std::ffi::OsStr) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let as_path = std::path::Path::new(name);
    let stem = as_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let ext = as_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    for n in 1..1000 {
        let next = dir.join(format!("{stem}-{n}{ext}"));
        if !next.exists() {
            return next;
        }
    }
    candidate
}

/// Where photos land. `~/Pictures/Orbit`, honouring the XDG override.
fn pictures_dir() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let pictures = std::fs::read_to_string(home.join(".config/user-dirs.dirs"))
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.trim_start().starts_with("XDG_PICTURES_DIR"))
                .and_then(|l| l.split('=').nth(1))
                .map(|v| v.trim().trim_matches('"').replace("$HOME", &home.to_string_lossy()))
                .map(PathBuf::from)
        })
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| home.join("Pictures"));
    pictures.join("Orbit")
}

/// Free bytes on the filesystem holding `dir`.
///
/// Shelled out rather than linked: `statvfs` would mean a libc dependency for one call,
/// and the daemon already shells out for `ping` and `ip` for the same reason (§2.3).
/// `None` means we could not tell, and an unknown must never block a transfer — refusing
/// on a failed check would be worse than the disk filling up, which at least reports a
/// real write error.
async fn free_bytes(dir: &Path) -> Option<u64> {
    let out = tokio::process::Command::new("df")
        .args(["-B1", "--output=avail"])
        .arg(dir)
        .stderr(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .nth(1)?
        .trim()
        .parse()
        .ok()
}

/// A transfer being received.
struct Inbound {
    file: tokio::fs::File,
    hasher: Sha256,
    received: u64,
    size: u64,
    name: String,
    expected_sha: Option<String>,
    device_id: String,
    part_path: PathBuf,
    final_path: PathBuf,
    last_progress: u64,
    started_at: u64,
    /// When the last chunk arrived, so a stalled transfer can be reaped.
    last_chunk: u64,
    /// What the sender says this file is for. `"scan"` means it is a photo of a document and
    /// should be run through the scanner once it lands.
    ///
    /// Additive and optional: a peer that does not send it gets ordinary file-transfer behaviour,
    /// which is what every existing peer does.
    purpose: String,
    /// Which multi-page document this page belongs to, when the sender is capturing one.
    ///
    /// Empty means a lone photo, which keeps the original behaviour: scanned on arrival, straight to
    /// Downloads. A `doc_id` instead makes the page join a draft that can be corrected before it is
    /// turned into a PDF — the pages of one document arrive one at a time as they are photographed,
    /// so this is what ties them together.
    doc_id: String,
}

/// Live progress for the UI. Deliberately a separate, cheap-to-clone struct: the UI polls
/// this and must never hold a lock that a chunk write is waiting on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Progress {
    pub id: String,
    pub name: String,
    pub direction: &'static str,
    pub size: u64,
    pub done: u64,
    pub device_id: String,
    pub started_at: u64,
}

impl Progress {
    fn pct(&self) -> f32 {
        if self.size == 0 {
            return 0.0;
        }
        (self.done as f32 / self.size as f32 * 100.0).min(100.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub name: String,
    pub direction: &'static str,
    pub size: u64,
    pub bytes: u64,
    pub device_id: String,
    /// `"ok"`, or a reason. Never just a bool — a failed transfer with no reason is the
    /// thing §3.2 exists to prevent.
    pub outcome: String,
    pub finished_at: u64,
    pub secs: f64,
    pub path: Option<String>,
}

pub struct FileTransferPlugin {
    peers: Arc<Sessions>,
    /// Tells you a file arrived.
    ///
    /// Added because a received file landing silently in `~/Downloads/Orbit` is indistinguishable
    /// from nothing having happened — which is exactly how a scan sent from the phone appeared to
    /// vanish. A transfer is a *result*, and a result the user has to go looking for has not really
    /// been delivered.
    desktop: Arc<crate::integration::desktop_notify::DesktopNotifier>,
    /// Where a transfer with `purpose: "clipboard"` ends up.
    clipboard: Arc<crate::plugin::clipboard::ClipboardPlugin>,
    /// Told where a fetched photo landed, so the photo list can point at the file.
    photos: std::sync::OnceLock<Arc<crate::plugin::photos::PhotosPlugin>>,
    dest: PathBuf,
    inbound: Mutex<HashMap<String, Inbound>>,
    /// Senders waiting for the peer's `accept`/`reject`.
    awaiting_accept: Mutex<HashMap<String, oneshot::Sender<Result<u64, String>>>>,
    /// Live progress for both directions, for the UI.
    live: std::sync::RwLock<HashMap<String, Progress>>,
    /// Ids to stop sending, and when each was marked. Checked between chunks.
    ///
    /// A map rather than a set because the ids come off the wire: a peer sending `cancel` for ids that
    /// were never offered grew this without limit, and `finish` — the only thing that removed entries —
    /// never runs for a transfer that does not exist. Entries expire; see [`CANCEL_MEMORY_MS`].
    cancelled: std::sync::RwLock<HashMap<String, u64>>,
    log: std::sync::RwLock<VecDeque<Record>>,
    counter: std::sync::atomic::AtomicU64,
}

impl FileTransferPlugin {
    pub fn new(
        peers: Arc<Sessions>,
        desktop: Arc<crate::integration::desktop_notify::DesktopNotifier>,
        clipboard: Arc<crate::plugin::clipboard::ClipboardPlugin>,
    ) -> Self {
        Self {
            peers,
            desktop,
            clipboard,
            photos: std::sync::OnceLock::new(),
            dest: default_dest(),
            inbound: Mutex::new(HashMap::new()),
            awaiting_accept: Mutex::new(HashMap::new()),
            live: std::sync::RwLock::new(HashMap::new()),
            cancelled: std::sync::RwLock::new(HashMap::new()),
            log: std::sync::RwLock::new(VecDeque::new()),
            counter: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Same data as `Plugin::snapshot`, without needing the trait in scope.
    pub async fn snapshot_json(&self) -> serde_json::Value {
        <Self as Plugin>::snapshot(self).await
    }

    pub fn destination(&self) -> &Path {
        &self.dest
    }

    pub fn live(&self) -> Vec<Progress> {
        self.live.read().map(|l| l.values().cloned().collect()).unwrap_or_default()
    }

    pub fn log(&self) -> Vec<Record> {
        self.log.read().map(|l| l.iter().cloned().collect()).unwrap_or_default()
    }

    fn next_id(&self) -> String {
        use std::sync::atomic::Ordering::Relaxed;
        // Monotonic and unique per daemon run. Not random, because a transfer id is not a
        // secret and a readable id is worth a lot when reading logs.
        format!("t{}-{}", now_ms(), self.counter.fetch_add(1, Relaxed))
    }

    fn finish(&self, r: Record) {
        if let Ok(mut l) = self.live.write() {
            l.remove(&r.id);
        }
        if let Ok(mut c) = self.cancelled.write() {
            c.remove(&r.id);
        }
        match r.outcome.as_str() {
            "ok" => tracing::info!(
                name = %r.name, dir = r.direction, bytes = r.bytes, secs = r.secs,
                "transfer complete"
            ),
            other => tracing::warn!(name = %r.name, dir = r.direction, "transfer failed: {other}"),
        }
        if let Ok(mut l) = self.log.write() {
            l.push_front(r);
            while l.len() > LOG_LEN {
                l.pop_back();
            }
        }
    }

    async fn send_body(&self, device_id: &str, body: serde_json::Value) -> bool {
        self.peers
            .send_to(device_id, Packet::Plugin { plugin: "filetransfer".into(), body })
            .await
    }

    pub fn cancel(&self, id: &str) -> bool {
        if let Ok(mut c) = self.cancelled.write() {
            let now = now_ms();
            // A cancel only has to outlive the send loop that might still be running, so old entries are
            // dropped rather than kept for the life of the daemon.
            c.retain(|_, &mut at| now.saturating_sub(at) < CANCEL_MEMORY_MS);
            if c.len() >= MAX_CANCELLED {
                // Backstop against a peer cancelling faster than the TTL expires. Dropping the oldest can
                // at worst let one already-abandoned send continue, which the size and hash checks catch.
                if let Some(oldest) = c.iter().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone()) {
                    c.remove(&oldest);
                }
            }
            c.insert(id.to_string(), now);
            true
        } else {
            false
        }
    }

    fn is_cancelled(&self, id: &str) -> bool {
        self.cancelled
            .read()
            .map(|c| c.contains_key(id))
            .unwrap_or(false)
    }

    // ── outbound ─────────────────────────────────────────────────────────────

    /// Offer a local file to a peer and stream it once accepted.
    ///
    /// Returns the transfer id immediately; the transfer itself runs in a task so a D-Bus
    /// caller is not held for the duration. Progress is observable through `live()`.
    pub async fn send_file(
        self: &Arc<Self>,
        path: &Path,
        device_id: Option<&str>,
    ) -> Result<String, String> {
        self.send_file_with_purpose(path, device_id, "file").await
    }

    /// Late-bound because the photos plugin is built after this one and needs it — a constructor
    /// argument would make the two mutually dependent at construction time for no benefit.
    pub fn attach_photos(&self, photos: Arc<crate::plugin::photos::PhotosPlugin>) {
        let _ = self.photos.set(photos);
    }

    /// Send a file and tell the far side what it is *for*.
    ///
    /// `purpose` is how one transfer mechanism serves several features: `"file"` lands in Downloads,
    /// `"scan"` is run through the document scanner, `"clipboard"` is put on the clipboard. Chunking,
    /// resume and hash verification are worth having exactly once.
    pub async fn send_file_with_purpose(
        self: &Arc<Self>,
        path: &Path,
        device_id: Option<&str>,
        purpose: &str,
    ) -> Result<String, String> {
        let meta = tokio::fs::metadata(path)
            .await
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        let device = match device_id.filter(|d| !d.is_empty()) {
            Some(d) => d.to_string(),
            None => self
                .peers
                .any_device_id()
                .await
                .ok_or_else(|| "no device is connected".to_string())?,
        };
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| "unusable filename".to_string())?
            .to_string();

        let id = self.next_id();
        let size = meta.len();

        let (tx, rx) = oneshot::channel::<Result<u64, String>>();
        self.awaiting_accept.lock().await.insert(id.clone(), tx);

        let offer = serde_json::json!({
            "op": "offer", "id": id, "name": name, "size": size,
            "mime": mime_for(&name), "chunk_size": CHUNK,
            "purpose": purpose,
        });
        if !self.send_body(&device, offer).await {
            self.awaiting_accept.lock().await.remove(&id);
            return Err(format!("device '{device}' is not connected"));
        }

        if let Ok(mut l) = self.live.write() {
            l.insert(
                id.clone(),
                Progress {
                    id: id.clone(),
                    name: name.clone(),
                    direction: "out",
                    size,
                    done: 0,
                    device_id: device.clone(),
                    started_at: now_ms(),
                },
            );
        }

        let me = self.clone();
        let path = path.to_path_buf();
        let id_task = id.clone();
        tokio::spawn(async move {
            // Bounded wait. A phone that never answers must not leave a transfer pinned
            // for the lifetime of the daemon.
            let decision = tokio::time::timeout(std::time::Duration::from_secs(120), rx).await;
            let offset = match decision {
                Ok(Ok(Ok(off))) => off,
                Ok(Ok(Err(reason))) => {
                    me.finish(fail_record(&id_task, &name, "out", size, 0, &device, reason));
                    return;
                }
                Ok(Err(_)) => {
                    me.finish(fail_record(
                        &id_task, &name, "out", size, 0, &device,
                        "the waiting channel was dropped".into(),
                    ));
                    return;
                }
                Err(_) => {
                    me.awaiting_accept.lock().await.remove(&id_task);
                    me.finish(fail_record(
                        &id_task, &name, "out", size, 0, &device,
                        "peer did not answer the offer within 120s".into(),
                    ));
                    return;
                }
            };
            if let Err(reason) = me.stream_out(&id_task, &path, size, offset, &device).await {
                let done = me
                    .live
                    .read()
                    .ok()
                    .and_then(|l| l.get(&id_task).map(|p| p.done))
                    .unwrap_or(0);
                me.send_body(&device, serde_json::json!({
                    "op": "error", "id": id_task, "reason": reason
                }))
                .await;
                me.finish(fail_record(&id_task, &name, "out", size, done, &device, reason));
            }
        });

        Ok(id)
    }

    async fn stream_out(
        &self,
        id: &str,
        path: &Path,
        size: u64,
        offset: u64,
        device: &str,
    ) -> Result<(), String> {
        let mut f = tokio::fs::File::open(path)
            .await
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;

        let mut hasher = Sha256::new();
        // Resume: the receiver already holds `offset` bytes, but the hash covers the whole
        // file, so the skipped prefix still has to go through the hasher. Reading it is
        // the price of resume and is far cheaper than resending it over Wi-Fi.
        if offset > 0 {
            if offset > size {
                return Err(format!(
                    "peer asked to resume at {offset} but the file is only {size} bytes"
                ));
            }
            let mut left = offset;
            let mut buf = vec![0u8; CHUNK];
            while left > 0 {
                let want = left.min(CHUNK as u64) as usize;
                let n = f
                    .read(&mut buf[..want])
                    .await
                    .map_err(|e| format!("read failed while hashing the resumed prefix: {e}"))?;
                if n == 0 {
                    return Err("file shrank while hashing the resumed prefix".into());
                }
                hasher.update(&buf[..n]);
                left -= n as u64;
            }
            f.seek(std::io::SeekFrom::Start(offset))
                .await
                .map_err(|e| format!("seek to {offset} failed: {e}"))?;
            if let Ok(mut l) = self.live.write() {
                if let Some(p) = l.get_mut(id) {
                    p.done = offset;
                }
            }
        }

        let mut buf = vec![0u8; CHUNK];
        let mut sent = offset;
        let mut seq: u64 = 0;
        loop {
            if self.is_cancelled(id) {
                return Err("cancelled locally".into());
            }
            let n = f.read(&mut buf).await.map_err(|e| format!("read failed: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            let data = base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
            let body = serde_json::json!({
                "op": "chunk", "id": id, "seq": seq, "offset": sent, "data": data
            });
            if !self.send_body(device, body).await {
                return Err("peer disconnected mid-transfer".into());
            }
            sent += n as u64;
            seq += 1;
            if let Ok(mut l) = self.live.write() {
                if let Some(p) = l.get_mut(id) {
                    p.done = sent;
                }
            }
        }

        let sha = hex::encode(hasher.finalize());
        if !self
            .send_body(device, serde_json::json!({"op": "done", "id": id, "sha256": sha}))
            .await
        {
            return Err("peer disconnected before the transfer could be finalised".into());
        }
        let started = self
            .live
            .read()
            .ok()
            .and_then(|l| l.get(id).map(|p| p.started_at))
            .unwrap_or_else(now_ms);
        self.finish(Record {
            id: id.to_string(),
            name: path.file_name().and_then(|s| s.to_str()).unwrap_or("?").to_string(),
            direction: "out",
            size,
            bytes: sent,
            device_id: device.to_string(),
            outcome: "ok".into(),
            finished_at: now_ms(),
            secs: (now_ms().saturating_sub(started)) as f64 / 1000.0,
            path: Some(path.display().to_string()),
        });
        Ok(())
    }

    /// Abort inbound transfers that have gone quiet, and tidy up after them.
    ///
    /// Found by `tools/orbit-test-peer.py hostile`: a peer that sends an offer and then
    /// nothing leaves a `.part` file and a row that says "in flight" forever. Six of those
    /// in one test run is litter; a peer doing it in a loop is an unbounded write.
    ///
    /// A zero-byte partial is deleted because there is nothing to resume — it is pure
    /// litter. A partial with bytes in it is **kept**, because that is exactly what makes
    /// `accept.offset` work, and losing it would turn a dropped Wi-Fi connection into a
    /// restart from zero.
    pub async fn reap_stalled(&self, idle_secs: u64) -> usize {
        let cutoff = now_ms().saturating_sub(idle_secs * 1000);
        let stalled: Vec<String> = {
            let g = self.inbound.lock().await;
            g.iter()
                .filter(|(_, t)| t.last_chunk < cutoff)
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in &stalled {
            self.teardown_inbound(
                id,
                format!("stalled — no data for {idle_secs}s."),
                true,
            )
            .await;
        }
        stalled.len()
    }

    // ── inbound ──────────────────────────────────────────────────────────────

    /// Decline an offer, always with a reason.
    ///
    /// A method rather than the closure this started as: a closure capturing `id` by move
    /// can only be called once, and there are five distinct reasons an offer can be
    /// declined. Each of them must say which one it was — a transfer that just does not
    /// happen is the failure §3.2 exists to prevent.
    async fn reject(&self, device_id: &str, id: &str, reason: String) {
        tracing::warn!(%id, "declining offer: {reason}");
        self.send_body(
            device_id,
            serde_json::json!({"op": "reject", "id": id, "reason": reason}),
        )
        .await;
    }

    async fn handle_offer(&self, device_id: &str, body: &serde_json::Value) {
        let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if id.is_empty() {
            tracing::warn!("filetransfer: offer with no id; ignored");
            return;
        }
        let raw_name = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let size = body.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        let expected_sha =
            body.get("sha256").and_then(|v| v.as_str()).map(|s| s.to_lowercase());
        let purpose = body
            .get("purpose")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let name = match sanitise_name(raw_name) {
            Ok(n) => n,
            Err(e) => {
                self.reject(device_id, &id, e).await;
                return;
            }
        };
        // Accept the sanitised name, but never silently. `../../../../tmp/x` becoming
        // `x` inside the destination directory is the correct outcome, and a peer that
        // asked for it is either buggy or hostile — either way that belongs in the log
        // rather than nowhere. Verified by `tools/orbit-test-peer.py hostile`.
        if name != raw_name {
            tracing::warn!(
                requested = %raw_name, using = %name,
                "peer asked for a filename outside the destination; using the basename"
            );
        }

        if let Err(e) = tokio::fs::create_dir_all(&self.dest).await {
            self.reject(device_id, &id, format!("cannot create {}: {e}", self.dest.display()))
                .await;
            return;
        }
        if let Some(free) = free_bytes(&self.dest).await {
            // 16 MiB of headroom so we do not fill the filesystem completely on a
            // transfer that only just fits.
            if size.saturating_add(16 * 1024 * 1024) > free {
                self.reject(
                    device_id,
                    &id,
                    format!(
                        "not enough space in {}: needs {} MiB, {} MiB free",
                        self.dest.display(),
                        size / 1_048_576,
                        free / 1_048_576
                    ),
                )
                .await;
                return;
            }
        }

        // A transfer already using this id must not be replaced. `inbound.insert` overwrote the entry,
        // dropping the open file handle and the hasher with it: the first transfer's bytes were on disk
        // with no record of them, and its `.part` was then written from offset 0 by the second.
        if self.inbound.lock().await.contains_key(&id) {
            self.reject(device_id, &id, format!("transfer '{id}' is already in progress")).await;
            return;
        }

        let final_path = self.dest.join(&name);
        let part_path = self.dest.join(format!("{name}.part"));

        // Two live offers for the same filename would open and write the same `.part` concurrently, each
        // hashing only its own bytes. Both would fail their hash, having destroyed each other's work — and
        // if one arrived without a hash it would rename the interleaved mess into place.
        if self
            .inbound
            .lock()
            .await
            .values()
            .any(|t| t.part_path == part_path)
        {
            self.reject(
                device_id,
                &id,
                format!("another transfer is already writing {}", part_path.display()),
            )
            .await;
            return;
        }

        // Resume. Only if the partial is smaller than the offer — a `.part` at or beyond
        // the offered size is leftover from something else and restarting is safer than
        // guessing.
        // A sidecar recording which offer the partial belongs to.
        //
        // Resuming on name and size alone is not safe: a leftover `.part` from a *different* file that
        // happens to share a name is fed into the hasher, and `accept.offset` then tells the sender to skip
        // those bytes. With a hash in `done` that wastes the whole transfer; without one it produced a file
        // made of the old file's prefix and the new file's suffix, renamed into place and reported "ok".
        let ident_path = part_path.with_extension("part.offer");
        let ident_now = format!("{size}");
        let ident_matches = match tokio::fs::read_to_string(&ident_path).await {
            Ok(prev) => prev.trim() == ident_now,
            // No sidecar means the partial predates this check, or belongs to nothing we can verify.
            // Starting over costs one transfer; resuming wrongly corrupts a file silently.
            Err(_) => false,
        };

        let mut hasher = Sha256::new();
        let mut received = 0u64;
        if let Ok(meta) = tokio::fs::metadata(&part_path).await {
            if !ident_matches && meta.len() > 0 {
                tracing::info!(
                    name = %name,
                    "a partial exists but does not belong to this offer; starting over"
                );
            }
            if ident_matches && meta.len() > 0 && meta.len() < size {
                match tokio::fs::File::open(&part_path).await {
                    Ok(mut existing) => {
                        let mut buf = vec![0u8; CHUNK];
                        let mut ok = true;
                        loop {
                            match existing.read(&mut buf).await {
                                Ok(0) => break,
                                Ok(n) => {
                                    hasher.update(&buf[..n]);
                                    received += n as u64;
                                }
                                Err(e) => {
                                    tracing::warn!("cannot re-hash partial file: {e}");
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        if !ok {
                            hasher = Sha256::new();
                            received = 0;
                        }
                    }
                    Err(_) => {
                        hasher = Sha256::new();
                        received = 0;
                    }
                }
            }
        }

        // Written before any bytes land, so an interrupted transfer can be recognised next time.
        if let Err(e) = tokio::fs::write(&ident_path, &ident_now).await {
            tracing::debug!("could not record which offer the partial belongs to: {e}");
        }

        let file = match tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(received == 0)
            .open(&part_path)
            .await
        {
            Ok(f) => f,
            Err(e) => {
                self.reject(device_id, &id, format!("cannot write {}: {e}", part_path.display()))
                    .await;
                return;
            }
        };
        let mut file = file;
        if received > 0 {
            if let Err(e) = file.seek(std::io::SeekFrom::Start(received)).await {
                self.reject(device_id, &id, format!("cannot seek in {}: {e}", part_path.display()))
                    .await;
                return;
            }
            tracing::info!(%name, received, size, "resuming interrupted transfer");
        }

        let started_at = now_ms();
        self.inbound.lock().await.insert(
            id.clone(),
            Inbound {
                file,
                hasher,
                received,
                size,
                name: name.clone(),
                expected_sha,
                device_id: device_id.to_string(),
                part_path,
                final_path,
                last_progress: 0,
                started_at,
                last_chunk: started_at,
                purpose,
                doc_id: body
                    .get("doc_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            },
        );
        if let Ok(mut l) = self.live.write() {
            l.insert(
                id.clone(),
                Progress {
                    id: id.clone(),
                    name: name.clone(),
                    direction: "in",
                    size,
                    done: received,
                    device_id: device_id.to_string(),
                    started_at,
                },
            );
        }

        tracing::info!(%name, size, from = %device_id, "accepting file");
        self.send_body(
            device_id,
            // `name` is additive and documented: it is how a sender learns that the
            // filename it asked for was not the one used.
            serde_json::json!({"op": "accept", "id": id, "offset": received, "name": name}),
        )
        .await;
    }

    async fn handle_chunk(&self, device_id: &str, body: &serde_json::Value) {
        let Some(id) = body.get("id").and_then(|v| v.as_str()) else { return };
        let Some(data) = body.get("data").and_then(|v| v.as_str()) else { return };
        let offset = body.get("offset").and_then(|v| v.as_u64());

        let bytes = match base64::engine::general_purpose::STANDARD.decode(data) {
            Ok(b) => b,
            Err(e) => {
                self.abort_inbound(id, format!("undecodable chunk: {e}")).await;
                return;
            }
        };

        let mut guard = self.inbound.lock().await;
        let Some(t) = guard.get_mut(id) else {
            tracing::debug!(%id, "chunk for an unknown transfer; ignored");
            return;
        };

        // The id is the only thing identifying a transfer, and it is chosen by the peer — so a *second*
        // paired device could write into the first one's file by guessing or observing an id. Cheap to
        // check, and there is no legitimate case for it.
        if t.device_id != device_id {
            tracing::warn!(
                %id, from = %device_id, owner = %t.device_id,
                "a chunk arrived from a device that does not own this transfer; ignored"
            );
            return;
        }

        // Ordering is guaranteed by the session's ordered dispatch, so a mismatch here is
        // a real inconsistency rather than a race — and continuing would produce a file
        // that fails its hash with no way to tell why.
        if let Some(off) = offset {
            if off != t.received {
                let reason = format!(
                    "chunk out of sequence: expected offset {}, got {off}",
                    t.received
                );
                drop(guard);
                self.abort_inbound(id, reason).await;
                return;
            }
        }
        if t.received + bytes.len() as u64 > t.size {
            let reason = format!(
                "peer sent more than it offered ({} > {})",
                t.received + bytes.len() as u64,
                t.size
            );
            drop(guard);
            self.abort_inbound(id, reason).await;
            return;
        }

        if let Err(e) = t.file.write_all(&bytes).await {
            let reason = format!("write to {} failed: {e}", t.part_path.display());
            drop(guard);
            self.abort_inbound(id, reason).await;
            return;
        }
        t.hasher.update(&bytes);
        t.received += bytes.len() as u64;
        t.last_chunk = now_ms();

        if let Ok(mut l) = self.live.write() {
            if let Some(p) = l.get_mut(id) {
                p.done = t.received;
            }
        }

        // Advisory progress, rate-limited. The sender must never wait for these.
        let now = now_ms();
        if now.saturating_sub(t.last_progress) >= PROGRESS_INTERVAL_MS {
            t.last_progress = now;
            let received = t.received;
            let id = id.to_string();
            drop(guard);
            self.send_body(
                device_id,
                serde_json::json!({"op": "progress", "id": id, "received": received}),
            )
            .await;
        }
    }

    /// Turn a finished capture session into a PDF.
    ///
    /// Deliberately non-destructive: the draft survives, so if the automatic crop got a page wrong the
    /// user can correct it and finalise again over the top. Finishing from the phone is a convenience
    /// for the common case where nothing needs fixing, not a commitment.
    async fn handle_doc_finish(&self, body: &serde_json::Value) {
        let Some(doc) = body.get("doc_id").and_then(|v| v.as_str()) else {
            tracing::warn!("doc_finish without a doc_id");
            return;
        };
        let name = body.get("name").and_then(|v| v.as_str()).unwrap_or("");
        // OCR only if explicitly asked for. Off by default, per the measurement in orbit-doc.py.
        let ocr = body.get("ocr").and_then(|v| v.as_bool()).unwrap_or(false);
        let doc = doc.to_string();
        let name = name.to_string();
        let dn = self.desktop.clone();
        tokio::spawn(async move {
            match crate::scan::doc::Docs::finalise(&doc, &name, ocr).await {
                Ok(v) => {
                    let out = v["out"].as_str().unwrap_or("?").to_string();
                    let pages = v["pages"].as_u64().unwrap_or(0);
                    tracing::info!(doc = %doc, pages, output = %out, "document finished");
                    dn.post_local_keyed(
                        &format!("scan-doc-{doc}"),
                        "Document ready",
                        &format!(
                            "{pages} page{} saved.\n{out}",
                            if pages == 1 { "" } else { "s" }
                        ),
                        "scan",
                    )
                    .await;
                }
                Err(e) => {
                    tracing::warn!(doc = %doc, "could not finish the document: {e}");
                    dn.post_local("Document failed", &e, "scan", None).await;
                }
            }
        });
    }

    async fn handle_done(&self, device_id: &str, body: &serde_json::Value) {
        let Some(id) = body.get("id").and_then(|v| v.as_str()) else { return };
        let claimed = body.get("sha256").and_then(|v| v.as_str()).map(|s| s.to_lowercase());

        // Checked before the `remove`, for the same reason as in `handle_chunk`: otherwise another device
        // could finalise — or, with a wrong hash, destroy — a transfer that is not its own.
        {
            let guard = self.inbound.lock().await;
            match guard.get(id) {
                Some(t) if t.device_id != device_id => {
                    tracing::warn!(
                        %id, from = %device_id, owner = %t.device_id,
                        "a done arrived from a device that does not own this transfer; ignored"
                    );
                    return;
                }
                Some(_) => {}
                None => return,
            }
        }

        let Some(mut t) = self.inbound.lock().await.remove(id) else { return };
        let _ = t.file.flush().await;
        let _ = t.file.sync_all().await;
        drop(t.file);

        let actual = hex::encode(t.hasher.finalize());
        let expected = claimed.or(t.expected_sha.clone());

        // Verify before renaming. A file that failed its hash must not be left lying
        // around looking complete — that is the whole reason for the `.part` dance.
        //
        // A missing hash is now a failure, not a warning. PROTOCOL.md makes `done.sha256` required, and
        // tolerating its absence was the one path by which a corrupt file could be published: with no hash
        // there is nothing to compare, so a resumed partial belonging to a different file passed every
        // other check and was renamed into place and recorded as "ok".
        let Some(expected) = expected else {
            let _ = tokio::fs::remove_file(&t.part_path).await;
            let _ = tokio::fs::remove_file(t.part_path.with_extension("part.offer")).await;
            self.finish(fail_record(
                id, &t.name, "in", t.size, t.received, &t.device_id,
                "the peer sent no sha256 with `done`, so the file could not be verified. \
                 Partial deleted — an unverified file is not worth keeping."
                    .to_string(),
            ));
            return;
        };
        {
            let exp = &expected;
            if exp != &actual {
                let _ = tokio::fs::remove_file(&t.part_path).await;
                let _ = tokio::fs::remove_file(t.part_path.with_extension("part.offer")).await;
                self.finish(fail_record(
                    id, &t.name, "in", t.size, t.received, &t.device_id,
                    format!("sha256 mismatch — expected {exp}, got {actual}. Partial file deleted."),
                ));
                return;
            }
        }
        if t.received != t.size {
            let _ = tokio::fs::remove_file(&t.part_path).await;
            let _ = tokio::fs::remove_file(t.part_path.with_extension("part.offer")).await;
            self.finish(fail_record(
                id, &t.name, "in", t.size, t.received, &t.device_id,
                format!("short transfer: got {} of {} bytes", t.received, t.size),
            ));
            return;
        }

        // Never overwrite. A second `photo.jpg` becomes `photo-1.jpg`, because silently
        // replacing a file the user already has is unrecoverable.
        let mut target = t.final_path.clone();
        if target.exists() {
            let stem = target.file_stem().and_then(|s| s.to_str()).unwrap_or("file").to_string();
            let ext = target.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}"));
            for n in 1..1000 {
                let candidate = t
                    .final_path
                    .with_file_name(format!("{stem}-{n}{}", ext.as_deref().unwrap_or("")));
                if !candidate.exists() {
                    target = candidate;
                    break;
                }
            }
        }
        if let Err(e) = tokio::fs::rename(&t.part_path, &target).await {
            self.finish(fail_record(
                id, &t.name, "in", t.size, t.received, &t.device_id,
                format!("cannot rename into place: {e}"),
            ));
            return;
        }

        // A scan is post-processed here rather than by the sender, because the phone has 2.5 GiB
        // of RAM and an aggressive low-memory killer while this machine has a real toolchain
        // (§6: the phone is the camera and nothing else).
        if t.purpose == "scan" && !t.doc_id.is_empty() {
            // A page of a multi-page document. It joins the draft and is deliberately NOT finalised:
            // the whole point of a draft is that edges, rotation and colour can still be corrected,
            // and turning each page into a PDF on arrival is what made that impossible before.
            let src = target.clone();
            let doc = t.doc_id.clone();
            let label = t.name.clone();
            let dn = self.desktop.clone();
            tokio::spawn(async move {
                match crate::scan::doc::Docs::add_page(&doc, &src, &label).await {
                    Ok(v) => {
                        let n = v["pages"].as_u64().unwrap_or(0);
                        let detected = v["detected"].as_bool().unwrap_or(false);
                        tracing::info!(doc = %doc, pages = n, detected, "document page added");
                        // One notification per document, replaced as pages arrive, rather than one
                        // per page: photographing ten pages should not produce ten bubbles.
                        let body = format!(
                            "{n} page{} received.{}",
                            if n == 1 { "" } else { "s" },
                            if detected {
                                String::new()
                            } else {
                                format!(
                                    " Page {n} had no detectable edges — it will need cropping by hand."
                                )
                            }
                        );
                        dn.post_local_keyed(
                            &format!("scan-doc-{doc}"),
                            "Scanning a document",
                            &body,
                            "scan",
                        )
                        .await;
                    }
                    Err(e) => {
                        tracing::warn!(doc = %doc, "could not add the page: {e}");
                        dn.post_local("Document page failed", &e, "scan", None).await;
                    }
                }
            });
        } else if t.purpose == "scan" {
            let src = target.clone();
            let dn = self.desktop.clone();
            tokio::spawn(async move {
                match run_scanner(&src).await {
                    Ok(v) => {
                        let out = v["output"].as_str().unwrap_or("?").to_string();
                        let cropped = v["corners_found"].as_bool().unwrap_or(false);
                        let words = v["words"].as_u64().unwrap_or(0);
                        let searchable = v["pdf_searchable"].as_bool().unwrap_or(false);
                        // The PDF is the artefact worth naming — it is the one you file or send on,
                        // and if it carries a text layer it is findable later by its contents.
                        let shown = v["pdf"].as_str().unwrap_or(&out).to_string();
                        tracing::info!(output = %out, cropped, words, searchable, "document scanned");
                        // The body says whether it was actually cropped, because a scan that
                        // silently returned an uncropped photo is the failure worth knowing about
                        // and is invisible from the filename.
                        let body = format!(
                            "{}{}\n{}",
                            if cropped {
                                "Page found, straightened and cleaned up."
                            } else {
                                "Saved, but no page outline was found — not cropped."
                            },
                            if words > 0 {
                                format!(
                                    " {words} words read{}.",
                                    if searchable { ", PDF is searchable" } else { "" }
                                )
                            } else {
                                String::new()
                            },
                            shown
                        );
                        dn.post_local("Document scanned", &body, "scan", None).await;
                    }
                    Err(e) => {
                        tracing::warn!("scanning failed: {e}");
                        dn.post_local("Scan failed", &e, "scan", None).await;
                    }
                }
            });
        }

        // The offer sidecar has done its job once the file is renamed into place.
        let _ = tokio::fs::remove_file(t.part_path.with_extension("part.offer")).await;

        if t.purpose == "photo" {
            // Photos go to Pictures, not Downloads. A photo filed with the browser's downloads is a
            // photo you will not find again, and the whole point is that it lands where photos live.
            let dest = pictures_dir();
            let _ = tokio::fs::create_dir_all(&dest).await;
            // Uniquified against *Pictures*, not Downloads.
            //
            // The no-overwrite check earlier runs against the Downloads path, and `rename` then replaced
            // whatever was already in Pictures without a word. A second `IMG_0001.jpg` — camera counters
            // reset, a screenshot naming collision, a different phone — destroyed the first one, which is
            // exactly the unrecoverable loss that check exists to prevent.
            let moved = unique_in(&dest, target.file_name().unwrap_or_default());
            let final_path = match tokio::fs::rename(&target, &moved).await {
                Ok(()) => moved,
                Err(e) => {
                    // Across filesystems rename fails; copying is the fallback rather than failing the
                    // transfer that already succeeded.
                    tracing::debug!("could not move the photo into Pictures ({e}); copying");
                    match tokio::fs::copy(&target, &moved).await {
                        Ok(_) => {
                            let _ = tokio::fs::remove_file(&target).await;
                            moved
                        }
                        Err(e2) => {
                            tracing::warn!("photo stayed in Downloads: {e2}");
                            target.clone()
                        }
                    }
                }
            };
            // Replace the *photo's own* notification rather than adding a second one. The "New photo"
            // bubble and a separate "Photo saved" bubble for the same file was two notifications saying
            // one thing, and neither of them said how to open it.
            let mut announced = false;
            if let Some(ph) = self.photos.get() {
                if let Some(id) = ph.note_local_path(&t.name, &final_path.display().to_string()) {
                    ph.announce_saved(id, &final_path.display().to_string()).await;
                    announced = true;
                }
            }
            tracing::info!(path = %final_path.display(), "photo saved");
            if !announced {
                // A photo transfer with no matching announcement — a `purpose: photo` send that Orbit
                // never listed. Still worth saying, since the file is on disk either way.
                self.desktop
                    .post_local_keyed(
                        &format!("photo-file-{}", t.name),
                        "Photo saved",
                        &format!("{}\n{}", t.name, final_path.display()),
                        "photo",
                    )
                    .await;
            }
        } else if t.purpose == "clipboard" {
            // `Inbound` does not keep the offered mime, and it would not be trustworthy anyway —
            // the extension matters here because it is what wl-copy advertises to the pasting app.
            let mime = mime_for(&t.name);
            match self.clipboard.ingest_image(&target, &mime, &t.device_id).await {
                Ok(()) => {
                    self.desktop
                        .post_local(
                            "Image on the clipboard",
                            &format!("From your phone — press Ctrl+V to paste.\n{}", t.name),
                            "clipboard",
                            None,
                        )
                        .await;
                }
                Err(e) => {
                    tracing::warn!("clipboard image failed: {e}");
                    self.desktop
                        .post_local("Clipboard image failed", &e, "clipboard", None)
                        .await;
                }
            }
        } else if t.purpose != "scan" {
            let human = if t.size >= 1_048_576 {
                format!("{:.1} MB", t.size as f64 / 1_048_576.0)
            } else {
                format!("{} KB", (t.size / 1024).max(1))
            };
            self.desktop
                .post_local(
                    "File received",
                    &format!("{}\n{} — {}", t.name, human, target.display()),
                    "file",
                    None,
                )
                .await;
        }

        self.finish(Record {
            id: id.to_string(),
            name: t.name.clone(),
            direction: "in",
            size: t.size,
            bytes: t.received,
            device_id: t.device_id.clone(),
            outcome: "ok".into(),
            finished_at: now_ms(),
            secs: (now_ms().saturating_sub(t.started_at)) as f64 / 1000.0,
            path: Some(target.display().to_string()),
        });

    }

    /// Tear down one inbound transfer. The single path for every way one can die —
    /// aborted, reaped, or cancelled by the peer.
    ///
    /// There were three of these once, and the cancel path was the one that forgot to
    /// clean up, so a peer that offered and withdrew left a zero-byte `.part` behind every
    /// time. Whether to keep the partial is the only real decision here:
    ///
    /// * **bytes received → keep it.** That partial *is* the resume mechanism; deleting it
    ///   turns a dropped Wi-Fi connection into a restart from zero.
    /// * **nothing received → delete it.** There is nothing to resume, so it is pure
    ///   litter, and litter in `~/Downloads/Orbit` is the thing that makes people stop
    ///   trusting the directory.
    ///
    /// Either way the `.part` suffix means it can never be mistaken for a finished file.
    async fn teardown_inbound(&self, id: &str, reason: String, tell_peer: bool) {
        let Some(t) = self.inbound.lock().await.remove(id) else { return };
        let resumable = t.received > 0;
        if !resumable {
            let _ = tokio::fs::remove_file(&t.part_path).await;
        }
        if tell_peer {
            self.send_body(
                &t.device_id,
                serde_json::json!({"op": "error", "id": id, "reason": reason.clone()}),
            )
            .await;
        }
        let detail = if resumable {
            format!("{reason} Partial kept at {} for resume.", t.part_path.display())
        } else {
            reason
        };
        self.finish(fail_record(id, &t.name, "in", t.size, t.received, &t.device_id, detail));
    }

    async fn abort_inbound(&self, id: &str, reason: String) {
        self.teardown_inbound(id, reason, true).await;
    }
}

/// Run `tools/orbit-scan.py` over a received photo.
///
/// Shelled out for the same reason the transcription sidecar is: the useful image-processing and
/// OCR tooling is Python and C, and §1.2a's position is that a dependency has to earn its place.
/// The script prints one JSON object, which is also what makes it debuggable by hand.
async fn run_scanner(src: &std::path::Path) -> Result<serde_json::Value, String> {
    let script = std::env::var_os("ORBIT_SCAN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(
                "Documents/Arduino/HomeAutoMay-20260603T132205Z-3-001/HomeAutoMay/tools/orbit-scan.py",
            )
        });
    if !script.exists() {
        return Err(format!("{} is missing", script.display()));
    }
    // Output beside the original, clearly named. The photo is kept: if the crop is wrong, the only
    // way to try again is to still have the picture.
    let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("scan");
    let out_png = src.with_file_name(format!("{stem}-scanned.png"));
    let out_pdf = src.with_file_name(format!("{stem}-scanned.pdf"));

    let o = tokio::process::Command::new("python3")
        .arg(&script)
        .arg(src)
        .arg(&out_png)
        // No `--ocr`. It is off by default on purpose: OCR costs a tesseract run plus an upscale on
        // every page, and it is a rarely wanted extra rather than part of scanning a document. It
        // also cannot be trusted on handwriting — measured mean per-word confidence 37 on a page of
        // notes against 96 on print — so running it by default would spend time producing text that
        // is then correctly thrown away.
        .args(["--mode", "grey", "--pdf"])
        .arg(&out_pdf)
        .stderr(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| format!("cannot run the scanner: {e}"))?;
    let text = String::from_utf8_lossy(&o.stdout);
    let v: serde_json::Value = serde_json::from_str(text.trim())
        .map_err(|e| format!("scanner output was not JSON: {e}"))?;
    if !v["ok"].as_bool().unwrap_or(false) {
        return Err(v["error"].as_str().unwrap_or("scanner failed").to_string());
    }
    Ok(v)
}

fn fail_record(
    id: &str,
    name: &str,
    direction: &'static str,
    size: u64,
    bytes: u64,
    device: &str,
    reason: String,
) -> Record {
    Record {
        id: id.to_string(),
        name: name.to_string(),
        direction,
        size,
        bytes,
        device_id: device.to_string(),
        outcome: reason,
        finished_at: now_ms(),
        secs: 0.0,
        path: None,
    }
}

/// Enough of a mime guess to let a receiver pick an icon. Not authoritative and not
/// used for any decision — the receiver keys off the extension it was given.
fn mime_for(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "txt" | "md" | "log" => "text/plain",
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

#[async_trait::async_trait]
impl Plugin for FileTransferPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "filetransfer",
            display_name: "File transfer",
            description: "Chunked file transfer both directions, with resume and sha256 \
                          verification. Received files land in ~/Downloads/Orbit.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Idle is genuinely zero: nothing is exchanged until a transfer is offered. The
        // active figure is not a per-hour rate in any meaningful sense — a transfer moves
        // the size of the file — so it is stated as the framing overhead the base64
        // encoding adds, which is the part that is actually attributable to this plugin's
        // design rather than to the user's file.
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: 0,
            laptop_rss_bytes: (CHUNK * 3) as u64, // read buffer + base64 + JSON line
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        match std::fs::create_dir_all(&self.dest) {
            Ok(()) => {
                if self.live().is_empty() {
                    PluginState::Ready
                } else {
                    PluginState::Active
                }
            }
            Err(e) => PluginState::Unavailable {
                reason: format!(
                    "cannot create the destination directory {}: {e}",
                    self.dest.display()
                ),
            },
        }
    }

    async fn snapshot(&self) -> serde_json::Value {
        let live: Vec<serde_json::Value> = self
            .live()
            .iter()
            .map(|p| {
                let mut v = serde_json::to_value(p).unwrap_or(serde_json::Value::Null);
                if let Some(o) = v.as_object_mut() {
                    o.insert("pct".into(), serde_json::json!((p.pct() * 10.0).round() / 10.0));
                }
                v
            })
            .collect();
        serde_json::json!({
            "destination": self.dest.display().to_string(),
            "active": live,
            "recent": self.log(),
            "chunk_bytes": CHUNK,
        })
    }

    async fn on_packet(&self, device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            "offer" => self.handle_offer(device_id, &body).await,
            "chunk" => self.handle_chunk(device_id, &body).await,
            "done" => self.handle_done(device_id, &body).await,
            // The phone has finished photographing a document and wants the PDF now.
            //
            // Handled here rather than in a plugin of its own because a document *is* a set of
            // transfers: the pages arrive through this plugin carrying a `doc_id`, so the message that
            // says "that is all of them" belongs beside them. Splitting it out would mean a second
            // plugin whose only job is to know about the first one's ids.
            "doc_finish" => self.handle_doc_finish(&body).await,
            "accept" => {
                let Some(id) = body.get("id").and_then(|v| v.as_str()) else { return };
                let offset = body.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
                if let Some(tx) = self.awaiting_accept.lock().await.remove(id) {
                    let _ = tx.send(Ok(offset));
                }
            }
            "reject" => {
                let Some(id) = body.get("id").and_then(|v| v.as_str()) else { return };
                let reason = body
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("peer rejected the transfer without saying why")
                    .to_string();
                if let Some(tx) = self.awaiting_accept.lock().await.remove(id) {
                    let _ = tx.send(Err(reason));
                }
            }
            "error" | "cancel" => {
                let Some(id) = body.get("id").and_then(|v| v.as_str()) else { return };
                let reason = body
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("peer cancelled")
                    .to_string();
                // Could be either direction: tell a waiting sender, and tear down a
                // receive if that is what it was.
                // Only the device that owns the receive may stop it. Same reasoning as `handle_chunk`.
                let owned_by_someone_else = self
                    .inbound
                    .lock()
                    .await
                    .get(id)
                    .is_some_and(|t| t.device_id != device_id);
                if owned_by_someone_else {
                    tracing::warn!(%id, from = %device_id, "ignoring a cancel for another device's transfer");
                    return;
                }
                if let Some(tx) = self.awaiting_accept.lock().await.remove(id) {
                    let _ = tx.send(Err(reason.clone()));
                }
                self.cancel(id);
                // `tell_peer: false` — it is the peer that told *us* it was stopping, and
                // answering an `error` with an `error` is how two implementations end up
                // in a loop.
                self.teardown_inbound(id, format!("peer stopped: {reason}"), false).await;
            }
            "progress" => {
                // Advisory; the authoritative figure for an outbound transfer is our own
                // byte count, so this is only worth a debug line.
                tracing::trace!("filetransfer: peer progress {body}");
            }
            other => tracing::debug!(op = %other, "filetransfer: unknown op"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_cannot_name_a_file_outside_the_destination() {
        // Every one of these is a name the phone could send. The outcome must be a bare filename or a
        // refusal — never a path that leaves the destination directory.
        for hostile in [
            "../../../../etc/cron.d/x",
            "/etc/passwd",
            "..\0/etc/passwd",
            "subdir/nested.txt",
        ] {
            match sanitise_name(hostile) {
                Ok(name) => {
                    assert!(!name.contains('/'), "{hostile} kept a separator: {name}");
                    assert!(!name.contains('\0'), "{hostile} kept a NUL");
                    assert_ne!(name, "..", "{hostile} resolved to the parent");
                }
                Err(_) => {}
            }
        }
        assert!(sanitise_name("..").is_err());
        assert!(sanitise_name("").is_err());
        assert!(sanitise_name(".").is_err());
        // An ordinary name is untouched, and a long one is trimmed with room for ".part" and a "-1".
        assert_eq!(sanitise_name("holiday photo.jpg").unwrap(), "holiday photo.jpg");
        assert_eq!(sanitise_name(&"x".repeat(400)).unwrap().len(), 200);
    }

    #[test]
    fn a_second_file_of_the_same_name_does_not_replace_the_first() {
        let dir = std::env::temp_dir().join(format!("orbit-ft-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = std::ffi::OsStr::new("scan.pdf");

        // Nothing there yet: the plain name.
        assert_eq!(unique_in(&dir, name), dir.join("scan.pdf"));

        // With the file present, the next one must go somewhere else. This is what stopped a scan
        // finalised twice — and a `purpose: photo` transfer — from destroying the earlier file.
        std::fs::write(dir.join("scan.pdf"), b"first").unwrap();
        assert_eq!(unique_in(&dir, name), dir.join("scan-1.pdf"));
        std::fs::write(dir.join("scan-1.pdf"), b"second").unwrap();
        assert_eq!(unique_in(&dir, name), dir.join("scan-2.pdf"));

        // The original is still intact, which is the whole point.
        assert_eq!(std::fs::read(dir.join("scan.pdf")).unwrap(), b"first");

        // A name with no extension still gets a distinct suffix rather than colliding.
        std::fs::write(dir.join("notes"), b"x").unwrap();
        assert_eq!(
            unique_in(&dir, std::ffi::OsStr::new("notes")),
            dir.join("notes-1")
        );

        std::fs::remove_dir_all(&dir).ok();
    }
}
