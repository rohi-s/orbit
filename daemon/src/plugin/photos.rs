//! New photos from the phone.
//!
//! ## Thumbnails travel; originals do not, unless asked
//!
//! A phone camera produces 3-5 MB per shot. Streaming every one automatically would be the single
//! largest thing Orbit does to a data plan, to deliver files that are mostly never looked at on the
//! laptop. So a new photo sends a **thumbnail and its metadata** — a few KB — and the original is
//! fetched on request.
//!
//! Auto-fetch exists and is off by default. It is worth having because on USB tethering the transfer is
//! effectively free, but it is a decision the user makes rather than one made for them.
//!
//! ## Why the full image goes through file transfer
//!
//! Chunking, resume, hash verification and the stall sweep already exist there and are already tested.
//! A photo arrives with `purpose: "photo"`, which is what routes it to `~/Pictures/Orbit` instead of
//! Downloads — see `filetransfer.rs`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use super::{Plugin, PluginCost, PluginInfo, PluginState};
use crate::capability::LaptopManifest;
use crate::protocol::session::Sessions;
use crate::protocol::Packet;
use crate::transport::CONTROL_PLANE;

/// How many recent photos to remember. Enough to cover a burst without growing without bound.
const KEEP: usize = 200;

/// Largest thumbnail accepted, in base64 characters.
///
/// The phone sends a small JPEG; measured, they land around 4-6 KB. Without a cap, 200 retained entries
/// were 200 peer-chosen strings of any length — a megabyte each would sit in memory until the list rolled
/// them off, and the snapshot serialises them. Oversized ones are dropped to a thumbnail-less entry rather
/// than dropping the photo, because the metadata is still useful.
const MAX_THUMB_B64: usize = 64 * 1024;

/// The album on the phone that receives files sent from this laptop.
///
/// Photos in it are never announced or auto-fetched — see the note in the announce path.
const ORBIT_BUCKET: &str = "Orbit";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Photo {
    /// The phone's MediaStore id. Stable, and what `fetch` refers to.
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    /// Unix ms the photo was taken.
    #[serde(default)]
    pub at: i64,
    /// Album/folder on the phone, e.g. "Camera" or "Screenshots".
    #[serde(default)]
    pub bucket: String,
    /// Base64 JPEG thumbnail. Present for a new photo, dropped from snapshots to keep them small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_b64: Option<String>,
    /// Where the original landed, once it has been fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
}

fn announced_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local/share")
        });
    base.join("orbit/photos-announced.json")
}

fn load_announced() -> VecDeque<i64> {
    std::fs::read_to_string(announced_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<i64>>(&t).ok())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

pub struct PhotosPlugin {
    peers: Arc<Sessions>,
    desktop: Arc<crate::integration::desktop_notify::DesktopNotifier>,
    recent: RwLock<VecDeque<Photo>>,
    /// Fetch every new photo's original automatically. Off by default; see the module note.
    auto_fetch: AtomicBool,
    seen: AtomicU64,
    fetched: AtomicU64,
    thumb_bytes: AtomicU64,
    /// Ids already announced, persisted across restarts.
    ///
    /// `recent` alone was not enough and the gap was visible in use: it lives in memory, so every daemon
    /// restart emptied it, the phone re-announced its recent photos on reconnect exactly as designed, and
    /// all forty looked new. The result was a burst of identical-looking notifications on every restart and
    /// silence in between — reported as "so many notifications of the same thing, then quiet for hours".
    ///
    /// Only the ids are kept. Enough to recognise a photo, small enough that the file stays a few KB, and
    /// nothing in it is worth reading if the file leaks.
    announced: RwLock<VecDeque<i64>>,
}

impl PhotosPlugin {
    pub fn new(
        peers: Arc<Sessions>,
        desktop: Arc<crate::integration::desktop_notify::DesktopNotifier>,
    ) -> Self {
        Self {
            peers,
            desktop,
            recent: RwLock::new(VecDeque::new()),
            auto_fetch: AtomicBool::new(false),
            seen: AtomicU64::new(0),
            fetched: AtomicU64::new(0),
            thumb_bytes: AtomicU64::new(0),
            announced: RwLock::new(load_announced()),
        }
    }

    /// Has this photo already been announced, in this run or a previous one?
    fn already_announced(&self, id: i64) -> bool {
        self.announced
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&id)
    }

    /// Record an announcement, and persist it.
    fn note_announced(&self, id: i64) {
        {
            let mut a = self.announced.write().unwrap_or_else(|e| e.into_inner());
            if a.contains(&id) {
                return;
            }
            a.push_back(id);
            while a.len() > KEEP {
                a.pop_front();
            }
        }
        self.save_announced();
    }

    fn save_announced(&self) {
        let ids: Vec<i64> = self
            .announced
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect();
        let path = announced_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(&ids) {
            // Temp then rename, so a kill mid-write cannot leave a truncated file that fails to parse and
            // re-announces everything — which is the exact bug this file exists to prevent.
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    async fn send_body(&self, body: serde_json::Value) -> bool {
        let sessions = self.peers.list().await;
        let Some(s) = sessions.first() else { return false };
        s.send(Packet::Plugin {
            plugin: "photos".into(),
            body,
        })
        .await
    }

    /// Ask the phone for recent photos it has not told us about.
    pub async fn request_recent(&self, limit: u32) -> bool {
        self.send_body(serde_json::json!({"op": "list", "limit": limit}))
            .await
    }

    /// Ask the phone to send one original.
    pub async fn fetch(&self, id: i64) -> Result<(), String> {
        if !self.send_body(serde_json::json!({"op": "fetch", "id": id})).await {
            return Err("the phone is not connected".into());
        }
        Ok(())
    }

    pub fn set_auto_fetch(&self, on: bool) {
        self.auto_fetch.store(on, Ordering::Relaxed);
    }

    pub fn auto_fetch(&self) -> bool {
        self.auto_fetch.load(Ordering::Relaxed)
    }

    pub fn recent(&self) -> Vec<Photo> {
        self.recent
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// Record where a fetched original ended up, so the list can point at it.
    ///
    /// Returns the photo's id when it matched one, so the caller can update the notification to say where
    /// the file went. Silence here was the other half of the "where do I find it" problem: the fetch
    /// succeeded and nothing ever said where to.
    pub fn note_local_path(&self, name: &str, path: &str) -> Option<i64> {
        let mut r = self.recent.write().unwrap_or_else(|e| e.into_inner());
        // Matched by name because that is what survives the transfer: the offer carries the file's
        // name, not the MediaStore id it came from.
        if let Some(p) = r.iter_mut().find(|p| p.name == name) {
            p.local_path = Some(path.to_string());
            return Some(p.id);
        }
        None
    }

    /// Replace a photo's notification with one that says where the file is and offers to open it.
    pub async fn announce_saved(&self, id: i64, path: &str) {
        let name = std::path::Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(path);
        let dir = std::path::Path::new(path)
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.desktop
            .post_local_actions(
                &format!("photo-{id}"),
                "Photo saved from your phone",
                &format!("{name}\n{dir}"),
                "photo",
                &[
                    // The body click. Listed first so the dispatcher's "first non-default action" rule
                    // resolves it to `photo-open`, which is what clicking a photo should do; the folder
                    // stays a button. Before this, clicking the body only dismissed the notification,
                    // which is what the report was about.
                    ("default", "Open"),
                    (&format!("photo-open:{id}"), "Open"),
                    (&format!("photo-folder:{id}"), "Show folder"),
                ],
                1,
                -1,
            )
            .await;
    }

    /// Where a fetched original was saved, if it was.
    pub fn local_path_of(&self, id: i64) -> Option<String> {
        self.recent
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.local_path.clone())
    }

    fn remember(&self, mut photo: Photo) -> bool {
        let mut r = self.recent.write().unwrap_or_else(|e| e.into_inner());
        if r.iter().any(|p| p.id == photo.id) {
            return false;
        }
        if photo.thumb_b64.as_ref().is_some_and(|t| t.len() > MAX_THUMB_B64) {
            tracing::warn!(
                id = photo.id,
                bytes = photo.thumb_b64.as_ref().map_or(0, |t| t.len()),
                "dropping an oversized thumbnail; keeping the photo entry"
            );
            photo.thumb_b64 = None;
        }
        if let Some(t) = &photo.thumb_b64 {
            self.thumb_bytes
                .fetch_add(t.len() as u64, Ordering::Relaxed);
        }
        // Newest first, so the list reads the way a gallery does.
        photo.local_path = None;
        r.push_front(photo);
        while r.len() > KEEP {
            r.pop_back();
        }
        true
    }
}

#[async_trait::async_trait]
impl Plugin for PhotosPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "photos",
            display_name: "Photos",
            description: "New photos from the phone arrive as a thumbnail and a notification. \
                          The original is fetched on request, or automatically if you turn that on.",
            link_requirement: Some(&CONTROL_PLANE),
            requires: &[],
        }
    }

    async fn cost(&self) -> PluginCost {
        // Reported from what has actually crossed the link, not estimated. Idle is zero: nothing is
        // polled, and a photo only announces itself when one is taken.
        PluginCost {
            idle_bytes_per_hour: 0,
            active_bytes_per_hour: self.thumb_bytes.load(Ordering::Relaxed),
            laptop_rss_bytes: 512 * 1024, // dominated by up to KEEP thumbnails
            laptop_cpu_pct: 0.0,
            inhibits_suspend: false,
            phone_ma: None,
            phone_wakelock_secs_per_hour: None,
        }
    }

    async fn probe(&self, _caps: &LaptopManifest) -> PluginState {
        if self.seen.load(Ordering::Relaxed) == 0 {
            return PluginState::Degraded {
                reason: "no photos seen yet. The phone announces a photo when one is taken; \
                         run `orbitctl photos refresh` to ask for recent ones. If nothing arrives, \
                         the phone may not have media permission."
                    .into(),
            };
        }
        PluginState::Ready
    }

    async fn snapshot(&self) -> serde_json::Value {
        // Thumbnails are deliberately stripped here. A snapshot is fetched by anything that wants an
        // overview, and 200 base64 JPEGs would make that a megabyte of JSON.
        let list: Vec<Photo> = self
            .recent()
            .into_iter()
            .map(|mut p| {
                p.thumb_b64 = None;
                p
            })
            .collect();
        serde_json::json!({
            "recent": list,
            "auto_fetch": self.auto_fetch(),
            "seen": self.seen.load(Ordering::Relaxed),
            "fetched": self.fetched.load(Ordering::Relaxed),
            "thumbnail_bytes": self.thumb_bytes.load(Ordering::Relaxed),
            "note": "originals are fetched on request; only thumbnails arrive automatically",
        })
    }

    async fn on_packet(&self, _device_id: &str, body: serde_json::Value) {
        match body.get("op").and_then(|v| v.as_str()).unwrap_or("") {
            // One new photo, announced as it is taken.
            "new" => {
                let Some(photo) = body
                    .get("photo")
                    .and_then(|v| serde_json::from_value::<Photo>(v.clone()).ok())
                else {
                    return;
                };
                // Three questions, kept separate. Conflating the first two was the original bug and
                // conflating the last two was the fix's own bug.
                //
                // 1. Is it new to the list? In memory, and only decides what `orbitctl photos` shows.
                if !self.remember(photo.clone()) {
                    return;
                }
                // A photo the laptop itself sent, coming straight back.
                //
                // Files sent to the phone land in an album named after this project, so the phone's
                // MediaStore watcher sees "a new photo" and auto-fetch dutifully pulls it back —
                // observed 2026-09-10: sending one signature.jpg produced an `out` immediately
                // followed by an `in`, and doing it twice left `signature (1).jpg` in
                // ~/Downloads/Orbit. Not a runaway loop, because the laptop does not re-send, but
                // every image sent to the phone returned and accumulated a duplicate.
                //
                // Excluded by bucket rather than by remembering what was sent: the bucket *is* the
                // fact ("this album is what the laptop puts on the phone"), whereas a sent-file
                // ledger would need to survive restarts and match on content to be right.
                if photo.bucket.eq_ignore_ascii_case(ORBIT_BUCKET) {
                    tracing::debug!(
                        id = photo.id,
                        "ignoring a photo in the {ORBIT_BUCKET} album — the laptop put it there"
                    );
                    return;
                }
                // 2. Have we now seen it? Counted here, before any decision about notifying — the counter
                //    means "photos this run learned about" and a restart legitimately re-learns them.
                self.seen.fetch_add(1, Ordering::Relaxed);
                // 3. Have we already told the user? That has to survive a restart, or a reconnect
                //    re-announces everything and the user gets a burst of duplicates.
                if self.already_announced(photo.id) {
                    tracing::debug!(id = photo.id, "re-listed a photo without notifying again");
                    return;
                }
                self.note_announced(photo.id);
                tracing::info!(
                    id = photo.id,
                    bucket = %photo.bucket,
                    kb = photo.bytes / 1024,
                    "new photo on the phone"
                );

                let dims = if photo.width > 0 && photo.height > 0 {
                    format!("{}x{}", photo.width, photo.height)
                } else {
                    String::new()
                };
                let body_text = format!(
                    "{}{}{}",
                    photo.bucket,
                    if dims.is_empty() { String::new() } else { format!(" · {dims}") },
                    if self.auto_fetch() {
                        " · fetching".to_string()
                    } else {
                        format!(" · {} KB — not downloaded yet", photo.bytes / 1024)
                    }
                );
                // Buttons, not instructions. This used to end with "orbitctl photos get <id>" — a
                // notification telling you to go and type a command, for a file the notification is
                // already about. Auto-fetch is off by default deliberately (originals are megabytes over
                // the phone's link), so "Save" is the whole interaction and it belongs here.
                if self.auto_fetch() {
                    self.desktop
                        .post_local_keyed(
                            &format!("photo-{}", photo.id),
                            "New photo on your phone",
                            &body_text,
                            "photo",
                        )
                        .await;
                } else {
                    self.desktop
                        .post_local_actions(
                            &format!("photo-{}", photo.id),
                            "New photo on your phone",
                            &body_text,
                            "photo",
                            &[(&format!("photo-get:{}", photo.id), "Save to laptop")],
                            // Normal urgency and an ordinary timeout: a screenshot is news, not an
                            // emergency, and it should behave like any other notification.
                            1,
                            -1,
                        )
                        .await;
                }

                if self.auto_fetch() {
                    if let Err(e) = self.fetch(photo.id).await {
                        tracing::warn!("auto-fetch failed: {e}");
                    }
                }
            }
            // A batch, in reply to `list`.
            "photos" => {
                let list: Vec<Photo> = body
                    .get("photos")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let mut added = 0;
                for p in list {
                    if self.remember(p) {
                        added += 1;
                    }
                }
                if added > 0 {
                    self.seen.fetch_add(added as u64, Ordering::Relaxed);
                }
                // Deliberately silent: a list was asked for, so the answer is not news.
                tracing::info!(added, "photo list received");
            }
            "sending" => {
                self.fetched.fetch_add(1, Ordering::Relaxed);
                tracing::info!(
                    id = body.get("id").and_then(|v| v.as_i64()).unwrap_or(-1),
                    "the phone is sending a photo"
                );
            }
            "error" => {
                let why = body
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .unwrap_or("no reason given");
                tracing::warn!("photos: {why}");
            }
            other => tracing::debug!("photos: ignoring op '{other}'"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn plugin() -> PhotosPlugin {
        isolate_store();
        let conn = zbus::Connection::session().await.expect("session bus");
        PhotosPlugin::new(
            Arc::new(Sessions::default()),
            crate::integration::desktop_notify::DesktopNotifier::new(conn),
        )
    }

    fn photo(id: i64) -> serde_json::Value {
        serde_json::json!({
            "op": "new",
            "photo": {
                "id": id, "name": format!("IMG_{id}.jpg"), "bytes": 3_000_000u64,
                "width": 4000, "height": 3000, "at": 1_700_000_000_000i64,
                "bucket": "Camera", "thumb_b64": "AAAA"
            }
        })
    }

    /// Point the announced-id store at a scratch directory.
    ///
    /// Without this the tests read the developer's real `~/.local/share`, so whether they passed depended
    /// on which photos this machine had already been notified about — which is exactly the kind of test
    /// that passes for months and then fails for a reason unrelated to the change being made.
    fn isolate_store() {
        let dir = std::env::temp_dir().join(format!("orbit-photos-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_DATA_HOME", &dir);
        let _ = std::fs::remove_file(announced_path());
    }

    #[tokio::test]
    async fn the_same_photo_announced_twice_is_recorded_once() {
        // A resync re-announces recent photos. Counting them twice would inflate the list and
        // re-notify for something already seen.
        let p = plugin().await;
        p.on_packet("d", photo(1)).await;
        p.on_packet("d", photo(1)).await;
        assert_eq!(p.recent().len(), 1);
        assert_eq!(p.seen.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn newest_photo_comes_first() {
        let p = plugin().await;
        p.on_packet("d", photo(1)).await;
        p.on_packet("d", photo(2)).await;
        assert_eq!(p.recent()[0].id, 2);
    }

    #[tokio::test]
    async fn the_list_is_bounded() {
        let p = plugin().await;
        for id in 0..(KEEP as i64 + 25) {
            p.on_packet("d", photo(id)).await;
        }
        assert_eq!(p.recent().len(), KEEP, "an unbounded list would grow for ever on a busy camera");
        // The oldest fell off, not the newest.
        assert_eq!(p.recent()[0].id, KEEP as i64 + 24);
    }

    #[tokio::test]
    async fn snapshots_do_not_carry_thumbnails() {
        // 200 base64 JPEGs in a snapshot would make every overview request a megabyte.
        let p = plugin().await;
        p.on_packet("d", photo(1)).await;
        let snap = p.snapshot().await;
        let first = &snap["recent"][0];
        assert!(first["thumb_b64"].is_null(), "snapshot leaked a thumbnail");
        assert_eq!(first["id"].as_i64(), Some(1), "but the metadata is still there");
        // The thumbnail is still held for anything that asks for it directly.
        assert_eq!(p.recent()[0].thumb_b64.as_deref(), Some("AAAA"));
    }

    #[tokio::test]
    async fn auto_fetch_is_off_until_asked_for() {
        let p = plugin().await;
        assert!(!p.auto_fetch(), "a data plan is not something to opt someone into");
        p.set_auto_fetch(true);
        assert!(p.auto_fetch());
    }

    #[tokio::test]
    async fn a_fetched_original_is_linked_back_to_its_photo() {
        let p = plugin().await;
        p.on_packet("d", photo(7)).await;
        p.note_local_path("IMG_7.jpg", "/home/u/Pictures/Orbit/IMG_7.jpg");
        assert_eq!(
            p.recent()[0].local_path.as_deref(),
            Some("/home/u/Pictures/Orbit/IMG_7.jpg")
        );
        // A name that matches nothing must not panic or invent an entry.
        p.note_local_path("nope.jpg", "/tmp/x");
        assert_eq!(p.recent().len(), 1);
    }
}
