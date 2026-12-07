//! The document editor's model, edit history and text layer.
//!
//! `doc.rs` holds the *operations* — add a page, move a corner, make a PDF. This holds the thing they
//! act on: a typed document read straight off disk, the ordered history of every edit made to it, and
//! the recognised text with the position of every word. The visual editor is a front end onto exactly
//! this and adds no behaviour of its own, which is why this exists before any window does.
//!
//! ## Where a document lives, and why there
//!
//! One document is one directory under `~/.local/share/orbit/scans/<id>/`, the same directory the
//! draft already used, extended rather than paralleled. Everything the document is lives inside it:
//! the source photos, the renders, the previews, `meta.json`, the word sidecars, the history. Two
//! consequences that are the whole reason for the choice — `rm -r` on that directory is a complete
//! and consistent delete with nothing left dangling anywhere else, and there is no separate index
//! that can disagree with the files. An index in one place and megabytes of JPEG in another is how a
//! document ends up half-existing.
//!
//! Not in `~/Documents` or `~/Downloads`: a document under edit is working state, and a half-cropped
//! page appearing among the user's own files is misleading. What the user asked to keep — the PDF, the
//! exported text — goes to `~/Downloads/Orbit`, and that is the only thing that does.
//!
//! ## The on-disk format, and what a kill mid-write does to it
//!
//! Three kinds of file, with three different failure shapes, deliberately:
//!
//! * `meta.json` — the page index, owned by `orbit-doc.py`. Written to a temporary file and renamed,
//!   so a kill leaves either the old index or the new one, never half of one. `rename` is what buys
//!   that; without it a truncated index loses the whole document rather than one field, because
//!   nothing else knows which JPEG is page three.
//! * `history.jsonl` — this module's, one JSON object per line, opened `O_APPEND` and `fsync`ed per
//!   record. A kill can therefore leave exactly one damage shape: a partial final line. That line
//!   fails to parse and is *skipped and counted*, never truncated away — see [`append`]. Everything
//!   before it is intact by construction, because appending cannot disturb bytes already written.
//! * `<page>.words.json` — OCR output, temporary-file-and-rename like the index. A half-written words
//!   file does not read as partial text, it reads as a parse error, and the page then looks like it
//!   was never recognised at all.
//!
//! ## Destructive edits with a before-image, not a replayable log
//!
//! Geometry edits are **materialised**: `set` overwrites the page's corners in `meta.json` and
//! re-renders. The history stores the before-image and the after-image of each one, which is what
//! makes [`next_undo`] a single `set` rather than a replay from page one. The alternative — treating
//! the log as the only truth and rebuilding state from it — costs a perspective warp plus an enhance
//! pass per page per read, measured at roughly 1.5 s a page on this machine's photos, so opening a
//! twenty-page document would take half a minute of pure recomputation to arrive at a state already
//! sitting on disk.
//!
//! The cost of that choice, stated plainly: an edit made by running `orbit-doc.py` by hand is invisible
//! to the history, and the history's before-image is then wrong. [`check`] reports that as a gap
//! rather than pretending otherwise, by noticing `meta.json` is newer than the last recorded edit.
//!
//! Text corrections are the exception and are **append-only**: correcting a word writes nothing but a
//! history entry, and the corrected text is the OCR output with the entries replayed over it. That is
//! not symmetry for its own sake — it is the one case where the machine output gets regenerated
//! underneath the user's work. Re-running OCR rewrites `words.json` wholesale; if corrections lived
//! there they would be destroyed by it, and a person who fixed thirty words would lose thirty words to
//! a button labelled "recognise again". Kept in the history, they survive, and any correction whose
//! before-image no longer matches the fresh recognition is reported stale instead of being applied to
//! whatever word happens to sit at that index now.
//!
//! ## A single writer, unlike `meta.json`
//!
//! `meta.json` needs `flock` because it genuinely has several writer *processes* — a page landing in
//! the daemon while `orbitctl doc set` runs was measured losing three of four pages. The history has
//! one writer process, always: `orbitctl` is a D-Bus client and never touches these files, and the
//! Python script does not write the history. So a process-wide mutex is enough to keep sequence
//! numbers unique, and `O_APPEND` keeps whole lines from interleaving even if that assumption is
//! wrong one day.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The history file's name, inside the document's directory.
pub const JOURNAL: &str = "history.jsonl";

/// Serialises history appends so two concurrent edits cannot pick the same sequence number.
///
/// Not a lock on the file: see the module note on why one writer process is a safe assumption here
/// and not for `meta.json`.
static APPEND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// ── the model ──────────────────────────────────────────────────────────────

/// A document's page index, as `orbit-doc.py` writes it.
///
/// Every field defaults, because drafts created before a field existed are still perfectly good
/// documents and a missing key must not turn one into an error. That has already happened once in this
/// project's life with `removed`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Meta {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub created: i64,
    #[serde(default)]
    pub updated: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub pages: Vec<PageRec>,
    /// Removed but recoverable: the record moves here rather than being dropped, so `restore` has
    /// something to put back. The files were always kept; the record is what was missing.
    #[serde(default)]
    pub removed: Vec<PageRec>,
}

/// One page. `corners` are in the *upright original photo's* pixels — never the render's, never the
/// preview's — which is the invariant that lets every re-render start from full resolution.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PageRec {
    pub id: String,
    #[serde(default)]
    pub orig: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub added: i64,
    #[serde(default)]
    pub corners: Option<Vec<Vec<f64>>>,
    #[serde(default)]
    pub corners_source: String,
    #[serde(default)]
    pub detector: String,
    #[serde(default)]
    pub orig_size: Option<Vec<i64>>,
    #[serde(default)]
    pub rotate: i32,
    #[serde(default)]
    pub mode: String,
    /// The straightened, cleaned render. Called `page` on disk; renamed here because `page.page` reads
    /// like a mistake.
    #[serde(default, rename = "page")]
    pub render: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub thumb: String,
    pub size: Option<Vec<i64>>,
    /// The position it held when removed, so `restore` puts it back where it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<usize>,
}

/// What is actually on disk for a page, which is not the same question as what `meta.json` claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageState {
    /// Source photo and render both present. Fully editable.
    Ok,
    /// The source photo is gone but the render survives. The page can still be exported and read;
    /// its geometry is frozen, because every re-render starts from the original.
    SourceLost,
    /// Neither file is there. Nothing can be done with this page but remove it.
    Lost,
}

impl PageState {
    pub fn as_str(self) -> &'static str {
        match self {
            PageState::Ok => "ok",
            PageState::SourceLost => "source-lost",
            PageState::Lost => "lost",
        }
    }
}

/// One recognised word and where it sits.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Word {
    pub i: usize,
    pub text: String,
    #[serde(default)]
    pub conf: f64,
    /// `[x, y, w, h]` in the render's pixels. `box` on disk, because that is what it is; `bbox` here
    /// because `box` is a Rust keyword.
    #[serde(rename = "box", default)]
    pub bbox: Vec<i64>,
    #[serde(default)]
    pub block: i64,
    #[serde(default)]
    pub line: i64,
    /// Set when a history entry replaced this word's text. Carries what the machine originally read,
    /// so a UI can show the correction and a person can see what they overrode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
}

/// A page's recognised text, as written by `orbit-doc.py ocr`.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TextLayer {
    #[serde(default)]
    pub page: String,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub mean_confidence: Option<f64>,
    /// The render size the boxes were measured against. Recorded rather than assumed: moving a corner
    /// produces a differently sized render, and a box measured against the old one would be drawn on
    /// the wrong pixels. Comparing this with the page's current size is how [`check`] knows.
    #[serde(default)]
    pub space: Vec<i64>,
    #[serde(default)]
    pub words: Vec<Word>,
}

impl TextLayer {
    pub fn path(dir: &Path, page_id: &str) -> PathBuf {
        dir.join(format!("{page_id}.words.json"))
    }

    pub fn load(dir: &Path, page_id: &str) -> Option<TextLayer> {
        let text = std::fs::read_to_string(Self::path(dir, page_id)).ok()?;
        serde_json::from_str(&text).ok()
    }
}

// ── the history ────────────────────────────────────────────────────────────

/// One recorded edit.
///
/// `before` and `after` are whole settings snapshots rather than deltas. A delta needs the state it
/// was computed against to still be true, which is exactly what is not guaranteed once a page can be
/// edited from two places.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Edit {
    pub seq: u64,
    pub at: i64,
    /// Where the edit came from: `cli`, `peer` (the phone asked), or `daemon` (a page landing).
    pub by: String,
    /// `add`, `set`, `order`, `remove`, `restore`, `ocr`, `text`, `export`.
    pub op: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub page: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub before: Value,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub after: Value,
    /// This entry exists to reverse that sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoes: Option<u64>,
    /// This entry exists to re-apply that sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redoes: Option<u64>,
}

impl Edit {
    /// Whether undo can put this back.
    ///
    /// `ocr` is excluded because it produces regenerable machine output — "undoing" a recognition
    /// means nothing. `export` is excluded because its result is a file outside the document, and
    /// silently deleting something in `~/Downloads` is not an edit history's business. Undo and redo
    /// entries themselves are excluded so a chain of undos walks backwards through real edits instead
    /// of fighting itself.
    pub fn reversible(&self) -> bool {
        self.undoes.is_none()
            && self.redoes.is_none()
            && matches!(self.op.as_str(), "add" | "set" | "order" | "remove" | "restore" | "text")
    }

    /// One line for a person. Built here rather than in the CLI so every front end says the same
    /// thing about the same entry.
    pub fn summary(&self) -> String {
        let short = |p: &str| p.chars().take(9).collect::<String>();
        match self.op.as_str() {
            "add" => format!("added page {}", short(&self.page)),
            "set" => {
                let mut bits = Vec::new();
                let b = &self.before;
                let a = &self.after;
                if b.get("corners") != a.get("corners")
                    || b.get("corners_source") != a.get("corners_source")
                {
                    bits.push(format!(
                        "edges {} -> {}",
                        b.get("corners_source").and_then(Value::as_str).unwrap_or("?"),
                        a.get("corners_source").and_then(Value::as_str).unwrap_or("?")
                    ));
                }
                if b.get("rotate") != a.get("rotate") {
                    bits.push(format!(
                        "rotate {} -> {}",
                        b.get("rotate").and_then(Value::as_i64).unwrap_or(0),
                        a.get("rotate").and_then(Value::as_i64).unwrap_or(0)
                    ));
                }
                if b.get("mode") != a.get("mode") {
                    bits.push(format!(
                        "mode {} -> {}",
                        b.get("mode").and_then(Value::as_str).unwrap_or("?"),
                        a.get("mode").and_then(Value::as_str).unwrap_or("?")
                    ));
                }
                if bits.is_empty() {
                    bits.push("re-rendered".into());
                }
                format!("page {}: {}", short(&self.page), bits.join(", "))
            }
            "order" => format!(
                "reordered to {}",
                self.after
                    .get("order")
                    .and_then(Value::as_array)
                    .map(|a| a
                        .iter()
                        .map(|v| short(v.as_str().unwrap_or("?")))
                        .collect::<Vec<_>>()
                        .join(" "))
                    .unwrap_or_default()
            ),
            "remove" => format!("removed page {} (recoverable)", short(&self.page)),
            "restore" => format!("restored page {}", short(&self.page)),
            "ocr" => format!(
                "recognised text on {}: {} words, mean confidence {}",
                short(&self.page),
                self.after.get("words").and_then(Value::as_i64).unwrap_or(0),
                self.after
                    .get("mean_confidence")
                    .and_then(Value::as_f64)
                    .map(|c| format!("{c:.0}"))
                    .unwrap_or_else(|| "none".into())
            ),
            "text" => format!(
                "page {} word {}: {:?} -> {:?}",
                short(&self.page),
                self.after.get("word").and_then(Value::as_u64).unwrap_or(0),
                self.before.get("text").and_then(Value::as_str).unwrap_or(""),
                self.after.get("text").and_then(Value::as_str).unwrap_or("")
            ),
            "export" => format!(
                "exported {} to {}",
                self.after.get("format").and_then(Value::as_str).unwrap_or("?"),
                self.after.get("out").and_then(Value::as_str).unwrap_or("?")
            ),
            other => other.to_string(),
        }
    }
}

/// A whole history, plus what could not be read of it.
#[derive(Debug, Clone, Default)]
pub struct History {
    pub edits: Vec<Edit>,
    /// Lines that were on disk but did not parse. Almost always exactly one, at the end, from a kill
    /// mid-append. Counted and reported rather than hidden, because a document that lost an edit
    /// should say so.
    pub damaged: usize,
    pub next_seq: u64,
}

impl History {
    /// Sequence numbers that have been undone and not redone.
    pub fn undone(&self) -> HashSet<u64> {
        let mut out = HashSet::new();
        for e in &self.edits {
            if let Some(s) = e.undoes {
                out.insert(s);
            }
            if let Some(s) = e.redoes {
                out.remove(&s);
            }
        }
        out
    }
}

/// Read a document's whole history.
///
/// A document with no history file gets an empty one rather than an error: every draft on this
/// machine predates the history, and they are all still documents.
pub fn history(dir: &Path) -> History {
    let text = std::fs::read_to_string(dir.join(JOURNAL)).unwrap_or_default();
    let mut edits = Vec::new();
    let mut damaged = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Edit>(line) {
            Ok(e) => edits.push(e),
            Err(_) => damaged += 1,
        }
    }
    // By sequence rather than by file order, so a hand-inspected or hand-repaired file still reads in
    // the order the edits happened.
    edits.sort_by_key(|e| e.seq);
    let next_seq = edits.last().map(|e| e.seq + 1).unwrap_or(1);
    History { edits, damaged, next_seq }
}

/// Append one entry, durably. Returns the sequence number it was given.
///
/// The one interesting decision here is that a file not ending in a newline gets one written *before*
/// the new record instead of being truncated back to the last complete line. Truncating is the obvious
/// repair and it is wrong: it races with any other appender, and the fragment it destroys is the only
/// evidence of what was being written when the process died. Prefixing a newline turns the fragment
/// into its own line, which fails to parse and is counted as damaged, and the whole file remains
/// append-only — so no writer can ever remove bytes another writer just added.
///
/// A fragment that happens to be a complete JSON object — the kill landed between the object and its
/// newline — parses and is kept, which is correct: that record was fully written.
pub fn append(dir: &Path, mut edit: Edit) -> std::io::Result<u64> {
    let _guard = APPEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(dir)?;
    let path = dir.join(JOURNAL);

    if edit.seq == 0 {
        edit.seq = history(dir).next_seq;
    }
    if edit.at == 0 {
        edit.at = now();
    }
    let mut line = serde_json::to_string(&edit).map_err(std::io::Error::other)?;
    line.push('\n');

    let fresh = !path.exists();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).read(true).open(&path)?;
    let len = f.metadata()?.len();
    if len > 0 {
        f.seek(SeekFrom::Start(len - 1))?;
        let mut last = [0u8; 1];
        if f.read_exact(&mut last).is_ok() && last[0] != b'\n' {
            line.insert(0, '\n');
        }
    }
    f.write_all(line.as_bytes())?;
    // An edit history that is only in the page cache is not a history. This is one fsync per user
    // action, not per packet, so the cost is invisible where it sits.
    f.sync_all()?;
    if fresh {
        // The file's *directory entry* needs its own flush the first time, or a power cut can leave a
        // synced file that nothing points at.
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(edit.seq)
}

/// Record an edit, tolerating failure.
///
/// Deliberately infallible from the caller's point of view: by the time this runs the edit has already
/// happened to the document, so refusing it now would report a failure that did not occur. A failed
/// write is logged and shows up in [`check`] as a gap between the index and the history.
pub fn record(dir: &Path, by: &str, op: &str, page: &str, before: Value, after: Value) -> Option<u64> {
    let edit = Edit {
        seq: 0,
        at: 0,
        by: by.to_string(),
        op: op.to_string(),
        page: page.to_string(),
        before,
        after,
        undoes: None,
        redoes: None,
    };
    match append(dir, edit) {
        Ok(seq) => Some(seq),
        Err(e) => {
            tracing::warn!("document history not written for {}: {e}", dir.display());
            None
        }
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ── reading a document ─────────────────────────────────────────────────────

pub fn meta_path(dir: &Path) -> PathBuf {
    dir.join("meta.json")
}

pub fn read_meta(dir: &Path) -> Result<Meta, String> {
    let text = std::fs::read_to_string(meta_path(dir))
        .map_err(|_| format!("no document at {}", dir.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("unreadable document index: {e}"))
}

/// What is on disk for a page.
pub fn page_state(dir: &Path, p: &PageRec) -> PageState {
    let src = !p.orig.is_empty() && dir.join(&p.orig).exists();
    let render = !p.render.is_empty() && dir.join(&p.render).exists();
    match (src, render) {
        (true, _) => PageState::Ok,
        (false, true) => PageState::SourceLost,
        (false, false) => PageState::Lost,
    }
}

/// Find a page by id, by short id prefix, or by 1-based position — the same three ways the Python side
/// accepts, because a UI and a CLI should not disagree about what `2` means.
pub fn find_page<'a>(meta: &'a Meta, r: &str) -> Result<(usize, &'a PageRec), String> {
    if let Some(i) = meta.pages.iter().position(|p| p.id == r) {
        return Ok((i, &meta.pages[i]));
    }
    let hits: Vec<usize> = meta
        .pages
        .iter()
        .enumerate()
        .filter(|(_, p)| p.id.starts_with(r))
        .map(|(i, _)| i)
        .collect();
    if hits.len() == 1 {
        return Ok((hits[0], &meta.pages[hits[0]]));
    }
    if let Ok(n) = r.parse::<usize>() {
        if n >= 1 && n <= meta.pages.len() {
            return Ok((n - 1, &meta.pages[n - 1]));
        }
    }
    Err(format!(
        "no page '{r}'; have {:?}",
        meta.pages.iter().map(|p| &p.id[..p.id.len().min(9)]).collect::<Vec<_>>()
    ))
}

/// The whole document, as a UI would want it.
///
/// Read entirely in Rust, from the files. The alternative was already there — `orbit-doc.py show` —
/// and it costs **4.7 s** per document on this machine, because answering a question about a JSON file
/// makes it import OpenCV, numpy and Pillow first. `orbitctl doc list` over the four drafts here
/// measured **8.3 s**. That is unusable as the thing a UI calls to draw a page list, and it was never
/// image work in the first place.
pub fn model(dir: &Path) -> Result<Value, String> {
    let meta = read_meta(dir)?;
    let hist = history(dir);
    let undone = hist.undone();
    let corrections = correction_counts(&hist, &undone);

    let pages: Vec<Value> = meta
        .pages
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let state = page_state(dir, p);
            let text = TextLayer::load(dir, &p.id).map(|t| {
                // The boxes were measured against a render of `space`. If the page has been re-cropped
                // since, they no longer describe this render's pixels.
                let stale = !t.space.is_empty() && p.size.as_ref().is_some_and(|s| *s != t.space);
                json!({
                    "at": t.at, "engine": t.engine,
                    "words": t.words.len(),
                    "mean_confidence": t.mean_confidence,
                    "space": t.space,
                    "stale": stale,
                    "corrections": corrections.get(&p.id).copied().unwrap_or(0),
                })
            });
            json!({
                "n": i + 1,
                "id": p.id,
                "label": p.label,
                "corners_source": p.corners_source,
                "corners": p.corners,
                "rotate": p.rotate,
                "mode": p.mode,
                "size": p.size,
                "orig_size": p.orig_size,
                "orig": p.orig,
                "render": p.render,
                "preview": p.preview,
                "thumb": p.thumb,
                "state": state.as_str(),
                // Spelled out rather than left for the caller to infer from `state`: a UI that greys
                // out the corner handles should not have to know which states are which.
                "editable": state == PageState::Ok,
                "text": text,
            })
        })
        .collect();

    Ok(json!({
        "ok": true,
        // The directory name, because that is the id every command takes. `internal_id` is only the
        // stamp the draft was created with.
        "id": dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        "internal_id": meta.id,
        "name": meta.name,
        "created": meta.created,
        "updated": meta.updated,
        "dir": dir.display().to_string(),
        "pages": pages,
        "removed": meta.removed.iter().map(|p| json!({
            "id": p.id, "label": p.label, "was_at": p.removed_at,
        })).collect::<Vec<_>>(),
        "history": hist.edits.len(),
        "damaged_history_lines": hist.damaged,
    }))
}

/// How many applied corrections each page carries.
fn correction_counts(h: &History, undone: &HashSet<u64>) -> std::collections::HashMap<String, usize> {
    let mut out = std::collections::HashMap::new();
    for e in &h.edits {
        if e.op == "text" && !undone.contains(&e.seq) {
            *out.entry(e.page.clone()).or_insert(0) += 1;
        }
    }
    out
}

// ── the text layer, with corrections replayed ──────────────────────────────

/// One page's recognised words with every applied correction, plus the corrections that no longer fit.
///
/// Returns `None` if the page has never been recognised, which is different from a page that was
/// recognised and produced nothing.
pub fn page_text(dir: &Path, meta: &Meta, page_id: &str, h: &History) -> Option<Value> {
    let mut layer = TextLayer::load(dir, page_id)?;
    let undone = h.undone();
    let mut stale: Vec<Value> = Vec::new();
    let mut applied = 0usize;

    for e in &h.edits {
        if e.op != "text" || e.page != page_id || undone.contains(&e.seq) {
            continue;
        }
        let idx = e.after.get("word").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize;
        let want = e.before.get("text").and_then(Value::as_str).unwrap_or("");
        let to = e.after.get("text").and_then(Value::as_str).unwrap_or("");
        match layer.words.get_mut(idx) {
            // Matched against the word's *current* text, so a word corrected twice replays in order.
            Some(w) if w.text == want => {
                if w.was.is_none() {
                    w.was = Some(w.text.clone());
                }
                w.text = to.to_string();
                // A word a person read and retyped is not a guess any more.
                w.conf = 100.0;
                applied += 1;
            }
            other => {
                // The recognition underneath changed. Applying by index anyway would put someone's
                // correction on a different word, silently, which is worse than not applying it: the
                // page would read as confirmed when it is not.
                stale.push(json!({
                    "seq": e.seq, "word": idx, "expected": want, "text": to,
                    "found": other.map(|w| w.text.clone()),
                }));
            }
        }
    }

    let full: String = layer.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    let size = meta.pages.iter().find(|p| p.id == page_id).and_then(|p| p.size.clone());
    let stale_space = size.as_ref().is_some_and(|s| !layer.space.is_empty() && *s != layer.space);

    Some(json!({
        "page": page_id,
        "at": layer.at,
        "engine": layer.engine,
        "mean_confidence": layer.mean_confidence,
        "space": layer.space,
        "render_size": size,
        // The render has been remade since these boxes were measured. The words are still right; only
        // their positions are not.
        "positions_stale": stale_space,
        "corrections": applied,
        "stale_corrections": stale,
        "words": layer.words,
        "text": full,
    }))
}

/// Every page's text, in page order.
pub fn text(dir: &Path, page_ref: &str) -> Result<Value, String> {
    let meta = read_meta(dir)?;
    let h = history(dir);
    let ids: Vec<String> = if page_ref.is_empty() {
        meta.pages.iter().map(|p| p.id.clone()).collect()
    } else {
        vec![find_page(&meta, page_ref)?.1.id.clone()]
    };
    let pages: Vec<Value> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let mut v = page_text(dir, &meta, id, &h)
                .unwrap_or_else(|| json!({"page": id, "words": [], "text": "", "recognised": false}));
            v["n"] = json!(i + 1);
            v
        })
        .collect();
    Ok(json!({"ok": true, "id": dir.file_name().map(|s| s.to_string_lossy().to_string()),
              "pages": pages}))
}

/// Correct one recognised word.
///
/// Writes only a history entry — see the module note on why this is the one append-only edit. The
/// index is validated against the *corrected* text so a UI can send back the index of the word it
/// displayed, which is the only index it has.
pub fn fix_text(dir: &Path, page_ref: &str, word: usize, to: &str) -> Result<Value, String> {
    let meta = read_meta(dir)?;
    let (_, page) = find_page(&meta, page_ref)?;
    let h = history(dir);
    let current = page_text(dir, &meta, &page.id, &h).ok_or_else(|| {
        format!("page {} has no recognised text yet; run `orbitctl doc ocr` first", page.id)
    })?;
    let words = current["words"].as_array().cloned().unwrap_or_default();
    let Some(w) = words.get(word) else {
        return Err(format!(
            "page {} has {} words, so there is no word {word}",
            page.id,
            words.len()
        ));
    };
    let was = w["text"].as_str().unwrap_or("").to_string();
    let to = to.trim();
    if to.is_empty() {
        // Deleting a word is a different operation from correcting one — it changes the positions of
        // everything after it — and it is not built. Refused rather than approximated with an empty
        // string, which would leave a zero-width word in the middle of the page.
        return Err("a correction cannot be empty; deleting a word is not supported".into());
    }
    if to == was {
        return Err(format!("word {word} already reads {was:?}"));
    }
    let seq = append(
        dir,
        Edit {
            op: "text".into(),
            by: "cli".into(),
            page: page.id.clone(),
            before: json!({"word": word, "text": was}),
            after: json!({"word": word, "text": to}),
            ..Default::default()
        },
    )
    .map_err(|e| format!("cannot write the edit history: {e}"))?;
    Ok(json!({"ok": true, "seq": seq, "page": page.id, "word": word, "was": was, "text": to}))
}

// ── undo and redo ──────────────────────────────────────────────────────────

/// The entry the next undo should reverse: the newest reversible edit not already undone.
pub fn next_undo(h: &History) -> Option<&Edit> {
    let undone = h.undone();
    h.edits.iter().rev().find(|e| e.reversible() && !undone.contains(&e.seq))
}

/// The entry the next redo should re-apply: the newest edit that has been undone.
///
/// Newest-first, so undo-undo-redo-redo returns to where it started rather than to some interleaving.
pub fn next_redo(h: &History) -> Option<&Edit> {
    let undone = h.undone();
    h.edits.iter().rev().find(|e| undone.contains(&e.seq))
}

/// Record that a sequence number was undone (or redone). The reversal is a *new* entry, never an
/// edit of an old one: a history that can be rewritten is not a history, and an append-only file
/// cannot lose an earlier record to a crash while a later one is being written.
pub fn record_undo(dir: &Path, target: &Edit, redo: bool) -> Result<u64, String> {
    let (before, after) = if redo {
        (target.before.clone(), target.after.clone())
    } else {
        // Swapped, so this entry reads in the same direction as every other: `before` is what was
        // true, `after` is what is true now.
        (target.after.clone(), target.before.clone())
    };
    append(
        dir,
        Edit {
            op: target.op.clone(),
            by: "cli".into(),
            page: target.page.clone(),
            before,
            after,
            undoes: (!redo).then_some(target.seq),
            redoes: redo.then_some(target.seq),
            ..Default::default()
        },
    )
    .map_err(|e| format!("cannot write the edit history: {e}"))
}

// ── integrity ──────────────────────────────────────────────────────────────

/// What is wrong with this document, if anything.
///
/// Exists because a document is a directory of loose files that anything can delete, and the failure
/// is silent: the index still lists four pages, the previews still show four pages, and the export
/// fails at the end. Cheap enough — `stat` per file — to be worth running before showing a document.
pub fn check(dir: &Path) -> Result<Value, String> {
    let meta = read_meta(dir)?;
    let h = history(dir);

    let mut referenced: HashSet<String> = HashSet::new();
    referenced.insert("meta.json".into());
    referenced.insert(JOURNAL.into());
    referenced.insert(".lock".into());

    let mut pages = Vec::new();
    let mut broken = 0usize;
    for (i, p) in meta.pages.iter().enumerate() {
        let state = page_state(dir, p);
        if state != PageState::Ok {
            broken += 1;
        }
        for f in [&p.orig, &p.render, &p.preview, &p.thumb] {
            if !f.is_empty() {
                referenced.insert(f.clone());
            }
        }
        referenced.insert(format!("{}.words.json", p.id));
        pages.push(json!({
            "n": i + 1, "id": p.id, "state": state.as_str(),
            "source": p.orig, "source_present": dir.join(&p.orig).exists(),
            "render_present": !p.render.is_empty() && dir.join(&p.render).exists(),
            "preview_present": !p.preview.is_empty() && dir.join(&p.preview).exists(),
            "recognised": TextLayer::path(dir, &p.id).exists(),
            "editable": state == PageState::Ok,
            "exportable": state != PageState::Lost,
        }));
    }
    for p in &meta.removed {
        for f in [&p.orig, &p.render, &p.preview, &p.thumb] {
            if !f.is_empty() {
                referenced.insert(f.clone());
            }
        }
        referenced.insert(format!("{}.words.json", p.id));
    }

    // Files in the directory that no page claims. Not an error — a removed page's files sit here on
    // purpose until the draft is discarded — but a UI offering to reclaim space needs the number, and a
    // large one means something was interrupted.
    let mut unreferenced = 0usize;
    let mut unreferenced_bytes = 0u64;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if referenced.contains(&name) || name.starts_with('_') {
                continue;
            }
            unreferenced += 1;
            unreferenced_bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }

    // The index is newer than anything the history knows about, so something edited this document
    // without going through the daemon — `orbit-doc.py` run by hand, most likely. Undo's before-images
    // are then describing a state that no longer exists, which is worth saying out loud.
    let last_edit = h.edits.last().map(|e| e.at).unwrap_or(0);
    let gap = !h.edits.is_empty() && meta.updated > last_edit + 2;

    Ok(json!({
        "ok": true,
        "id": dir.file_name().map(|s| s.to_string_lossy().to_string()),
        "pages": pages,
        "broken_pages": broken,
        "removed_pages": meta.removed.len(),
        "history": h.edits.len(),
        "damaged_history_lines": h.damaged,
        "undone": h.undone().len(),
        "history_gap": gap,
        "unreferenced_files": unreferenced,
        "unreferenced_bytes": unreferenced_bytes,
        "healthy": broken == 0 && h.damaged == 0 && !gap,
    }))
}

// ── export ─────────────────────────────────────────────────────────────────

/// Write the document's text out, as plain text or as a full sidecar.
///
/// Separate from `finish`, which makes the PDF. Text is what the *editor* produces and the PDF is what
/// the document becomes, and they are wanted at different times: the text of a page whose confidence is
/// far too low for a PDF text layer is still the thing worth reading and correcting.
///
/// Lands in `~/Downloads/Orbit` alongside the PDFs, through the same never-overwrite helper, because a
/// second export of the same document should not destroy the first.
pub fn export(dir: &Path, format: &str) -> Result<Value, String> {
    let meta = read_meta(dir)?;
    let h = history(dir);
    if meta.pages.is_empty() {
        return Err("the document has no pages".into());
    }

    let stem: String = {
        let raw = if meta.name.trim().is_empty() {
            dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "document".into())
        } else {
            meta.name.clone()
        };
        let cleaned: String = raw.chars().filter(|c| c.is_alphanumeric() || " -_.".contains(*c)).collect();
        let cleaned = cleaned.trim().to_string();
        if cleaned.is_empty() {
            "document".into()
        } else {
            cleaned
        }
    };

    let (ext, body) = match format {
        "text" | "txt" | "" => {
            let mut out = String::new();
            let mut recognised = 0;
            for (i, p) in meta.pages.iter().enumerate() {
                out.push_str(&format!("--- page {} ({}) ---\n", i + 1, p.id));
                match page_text(dir, &meta, &p.id, &h) {
                    Some(v) => {
                        recognised += 1;
                        out.push_str(v["text"].as_str().unwrap_or(""));
                    }
                    // Named rather than left blank. A file with a silently empty page reads as a page
                    // with no writing on it, which is a different claim entirely.
                    None => out.push_str("[not recognised — run `orbitctl doc ocr` for this page]"),
                }
                out.push_str("\n\n");
            }
            if recognised == 0 {
                return Err("no page has been recognised yet; run `orbitctl doc ocr <id>` first".into());
            }
            ("txt", out)
        }
        "json" => {
            let pages: Vec<Value> = meta
                .pages
                .iter()
                .map(|p| {
                    page_text(dir, &meta, &p.id, &h).unwrap_or_else(|| json!({"page": p.id, "words": []}))
                })
                .collect();
            let doc = json!({
                "document": model(dir)?,
                "text": pages,
                "history": h.edits,
            });
            ("json", serde_json::to_string_pretty(&doc).unwrap_or_default())
        }
        other => return Err(format!("unknown export format {other:?}; use text or json")),
    };

    let dest = crate::plugin::filetransfer::default_dest();
    std::fs::create_dir_all(&dest).ok();
    let out = crate::plugin::filetransfer::unique_in(
        &dest,
        std::ffi::OsStr::new(&format!("{stem}.{ext}")),
    );
    // Temporary file and rename here too: an export interrupted half way should not leave a truncated
    // file in Downloads that looks like the finished thing.
    let tmp = out.with_extension(format!("{ext}.part"));
    std::fs::write(&tmp, body.as_bytes()).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &out).map_err(|e| format!("cannot place {}: {e}", out.display()))?;
    let bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);

    record(
        dir,
        "cli",
        "export",
        "",
        Value::Null,
        json!({"format": ext, "out": out.display().to_string(), "bytes": bytes}),
    );
    Ok(json!({"ok": true, "out": out.display().to_string(), "bytes": bytes,
              "format": ext, "pages": meta.pages.len()}))
}

// ── the operations, addressed by document id ───────────────────────────────

/// The editor's operations, named the way every other document command is: by document id.
///
/// The functions above take a directory so the tests can build a document by hand and never need a
/// camera, a phone or a `$HOME`. This is the thin layer that turns an id into one of those directories,
/// and it is what the D-Bus surface calls.
pub struct Editor;

impl Editor {
    fn dir(doc_id: &str) -> PathBuf {
        crate::scan::doc::Docs::dir_for(doc_id)
    }

    pub fn history(doc_id: &str) -> Result<Value, String> {
        history_view(&Self::dir(doc_id))
    }

    pub fn check(doc_id: &str) -> Result<Value, String> {
        check(&Self::dir(doc_id))
    }

    pub fn text(doc_id: &str, page: &str) -> Result<Value, String> {
        text(&Self::dir(doc_id), page)
    }

    pub fn fix_text(doc_id: &str, page: &str, word: usize, to: &str) -> Result<Value, String> {
        fix_text(&Self::dir(doc_id), page, word, to)
    }

    pub fn export(doc_id: &str, format: &str) -> Result<Value, String> {
        export(&Self::dir(doc_id), format)
    }

    /// Reverse the newest reversible edit, or re-apply the newest reversed one.
    ///
    /// The reversal is applied to the document *first* and only recorded if it worked, so a failure —
    /// most likely a page whose source photo has since been deleted, which makes re-rendering
    /// impossible — leaves the history describing the world as it actually is.
    pub async fn undo(doc_id: &str, redo: bool) -> Result<Value, String> {
        use crate::scan::doc::Docs;

        let dir = Self::dir(doc_id);
        // Fails early and clearly on a directory that is not a document, rather than reporting that
        // there is nothing to undo — which would be true but misleading.
        read_meta(&dir)?;
        let h = history(&dir);
        let target = if redo { next_redo(&h) } else { next_undo(&h) }.cloned();
        let Some(t) = target else {
            return Err(if redo {
                "nothing to redo".to_string()
            } else if h.edits.is_empty() {
                "this document has no recorded edits to undo".to_string()
            } else {
                "nothing left to undo".to_string()
            });
        };
        let want = if redo { t.after.clone() } else { t.before.clone() };

        match t.op.as_str() {
            "set" => {
                Docs::apply_settings(doc_id, &t.page, &want).await?;
            }
            "order" => {
                let ids: Vec<String> = want
                    .get("order")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                if ids.is_empty() {
                    return Err("that reorder recorded no page order to put back".into());
                }
                Docs::reorder_raw(doc_id, &ids.join(",")).await?;
            }
            // Removing and restoring are each other's reverse, so undo and redo are the same two calls
            // in the other order. The page's files were never deleted, which is what makes this
            // possible at all.
            "remove" => {
                if redo {
                    Docs::remove_page_raw(doc_id, &t.page).await?;
                } else {
                    let at = t.before.get("removed_at").and_then(Value::as_i64).unwrap_or(-1);
                    Docs::restore_page_raw(doc_id, &t.page, at).await?;
                }
            }
            "restore" => {
                if redo {
                    let at = t.after.get("at").and_then(Value::as_i64).unwrap_or(-1);
                    Docs::restore_page_raw(doc_id, &t.page, at).await?;
                } else {
                    Docs::remove_page_raw(doc_id, &t.page).await?;
                }
            }
            // Undoing an arrival is "I did not want that page", which is a removal — and still
            // recoverable, because removal is.
            "add" => {
                if redo {
                    Docs::restore_page_raw(doc_id, &t.page, -1).await?;
                } else {
                    Docs::remove_page_raw(doc_id, &t.page).await?;
                }
            }
            // Nothing on disk to put back. A correction *is* a history entry, so marking it undone is
            // the entire operation — the property that made keeping corrections out of `words.json`
            // worth the staleness handling.
            "text" => {}
            other => return Err(format!("a {other} edit cannot be undone")),
        }

        let seq = record_undo(&dir, &t, redo)?;
        Ok(json!({
            "ok": true, "seq": seq,
            "target": t.seq, "op": t.op, "page": t.page,
            "direction": if redo { "redo" } else { "undo" },
            "summary": t.summary(),
        }))
    }
}

/// The history, in a shape a front end can print without knowing the entry format.
pub fn history_view(dir: &Path) -> Result<Value, String> {
    // Reads the index only to fail early on a directory that is not a document at all, so
    // `doc history nonsense` says so instead of printing an empty history.
    read_meta(dir)?;
    let h = history(dir);
    let undone = h.undone();
    let entries: Vec<Value> = h
        .edits
        .iter()
        .map(|e| {
            json!({
                "seq": e.seq, "at": e.at, "by": e.by, "op": e.op, "page": e.page,
                "summary": e.summary(),
                "undone": undone.contains(&e.seq),
                "undoes": e.undoes, "redoes": e.redoes,
                "reversible": e.reversible(),
            })
        })
        .collect();
    Ok(json!({
        "ok": true,
        "entries": entries,
        "damaged_history_lines": h.damaged,
        "can_undo": next_undo(&h).map(|e| e.seq),
        "can_redo": next_redo(&h).map(|e| e.seq),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("orbit-editor-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A two-page document with one recognised page, written by hand so the tests need neither the
    /// Python side nor a camera.
    fn fixture(dir: &Path) {
        std::fs::write(dir.join("pA.orig.jpg"), b"jpeg").unwrap();
        std::fs::write(dir.join("pA.page.png"), b"png").unwrap();
        std::fs::write(dir.join("pB.orig.jpg"), b"jpeg").unwrap();
        std::fs::write(dir.join("pB.page.png"), b"png").unwrap();
        std::fs::write(
            meta_path(dir),
            json!({
                "id": "abc123", "created": 100, "updated": 100, "name": "Desk notes",
                "pages": [
                    {"id": "pA", "orig": "pA.orig.jpg", "page": "pA.page.png", "label": "one",
                     "corners": [[0.0,0.0],[10.0,0.0],[10.0,10.0],[0.0,10.0]],
                     "corners_source": "detected", "rotate": 0, "mode": "auto",
                     "size": [100, 140], "orig_size": [200, 280]},
                    {"id": "pB", "orig": "pB.orig.jpg", "page": "pB.page.png", "label": "two",
                     "corners": null, "corners_source": "none", "rotate": 90, "mode": "mono",
                     "size": [140, 100], "orig_size": [200, 280]}
                ]
            })
            .to_string(),
        )
        .unwrap();
        words(dir, "pA", &[("Invoice", 96.0), ("total", 94.0), ("f29e", 31.0)], [100, 140]);
    }

    fn words(dir: &Path, page: &str, ws: &[(&str, f64)], space: [i64; 2]) {
        let list: Vec<Value> = ws
            .iter()
            .enumerate()
            .map(|(i, (t, c))| json!({"i": i, "text": t, "conf": c, "box": [i as i64 * 20, 10, 18, 12],
                                      "block": 1, "line": 1}))
            .collect();
        std::fs::write(
            TextLayer::path(dir, page),
            json!({"page": page, "at": 200, "engine": "tesseract",
                   "mean_confidence": ws.iter().map(|w| w.1).sum::<f64>() / ws.len() as f64,
                   "space": space, "words": list})
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn a_history_round_trips_and_numbers_itself() {
        let d = scratch("seq");
        assert_eq!(append(&d, Edit { op: "add".into(), page: "pA".into(), ..Default::default() }).unwrap(), 1);
        assert_eq!(append(&d, Edit { op: "add".into(), page: "pB".into(), ..Default::default() }).unwrap(), 2);
        let h = history(&d);
        assert_eq!(h.edits.len(), 2);
        assert_eq!(h.next_seq, 3);
        assert_eq!(h.damaged, 0);
        // Timestamps are filled in, so an entry is never undatable.
        assert!(h.edits[0].at > 1_700_000_000);
    }

    #[test]
    fn a_kill_mid_append_costs_one_entry_and_nothing_else() {
        // The crash case. The daemon is killed part way through writing a record, so the file ends in
        // a fragment: everything before it must still be readable, the fragment must not be mistaken
        // for an entry, and the next append must still land.
        let d = scratch("torn");
        append(&d, Edit { op: "add".into(), page: "pA".into(), ..Default::default() }).unwrap();
        append(&d, Edit { op: "add".into(), page: "pB".into(), ..Default::default() }).unwrap();
        let path = d.join(JOURNAL);
        let intact = std::fs::read_to_string(&path).unwrap();
        {
            use std::io::Write as _;
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(br#"{"seq":3,"at":1,"by":"cli","op":"set","pa"#).unwrap();
        }

        let h = history(&d);
        assert_eq!(h.edits.len(), 2, "the two durable entries survive");
        assert_eq!(h.damaged, 1, "the fragment is counted, not silently dropped");

        let seq = append(&d, Edit { op: "order".into(), ..Default::default() }).unwrap();
        assert_eq!(seq, 3, "the torn record's number is free again — it was never durable");
        let h = history(&d);
        assert_eq!(h.edits.len(), 3);
        assert_eq!(h.damaged, 1);
        assert_eq!(h.edits[2].op, "order");

        // Nothing was truncated: the bytes written before the crash are all still there. This is the
        // property that makes the file safe for more than one appender.
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.starts_with(&intact), "an append must never remove earlier bytes");
        assert!(after.contains(r#""op":"set","pa"#), "the fragment is kept for inspection");
    }

    #[test]
    fn a_record_killed_between_the_object_and_its_newline_is_kept() {
        // The other half of the crash case, and the reason not to truncate at the last newline: this
        // record is complete. Only its terminator is missing.
        let d = scratch("nonewline");
        let e = Edit { seq: 7, at: 5, op: "set".into(), page: "pA".into(), ..Default::default() };
        std::fs::write(d.join(JOURNAL), serde_json::to_string(&e).unwrap()).unwrap();
        let h = history(&d);
        assert_eq!(h.edits.len(), 1);
        assert_eq!(h.damaged, 0);
        assert_eq!(append(&d, Edit { op: "order".into(), ..Default::default() }).unwrap(), 8);
        assert_eq!(history(&d).edits.len(), 2, "the missing newline is supplied, not the loss of a record");
    }

    #[test]
    fn a_document_reads_without_any_python() {
        let d = scratch("model");
        fixture(&d);
        let m = model(&d).unwrap();
        assert_eq!(m["name"], "Desk notes");
        assert_eq!(m["pages"].as_array().unwrap().len(), 2);
        assert_eq!(m["pages"][0]["state"], "ok");
        assert_eq!(m["pages"][0]["editable"], true);
        assert_eq!(m["pages"][0]["text"]["words"], 3);
        assert_eq!(m["pages"][1]["text"], Value::Null);
        assert_eq!(m["pages"][1]["rotate"], 90);
    }

    #[test]
    fn a_page_whose_photo_was_deleted_is_frozen_but_not_lost() {
        let d = scratch("orphan");
        fixture(&d);
        std::fs::remove_file(d.join("pA.orig.jpg")).unwrap();
        let m = model(&d).unwrap();
        assert_eq!(m["pages"][0]["state"], "source-lost");
        assert_eq!(m["pages"][0]["editable"], false, "no re-render is possible without the original");
        let c = check(&d).unwrap();
        assert_eq!(c["pages"][0]["exportable"], true, "the render it already has is still a page");
        assert_eq!(c["broken_pages"], 1);
        assert_eq!(c["healthy"], false);

        std::fs::remove_file(d.join("pA.page.png")).unwrap();
        let c = check(&d).unwrap();
        assert_eq!(c["pages"][0]["state"], "lost");
        assert_eq!(c["pages"][0]["exportable"], false);
    }

    #[test]
    fn corrections_replay_in_order_over_the_machine_text() {
        let d = scratch("fix");
        fixture(&d);
        let r = fix_text(&d, "1", 2, "£29").unwrap();
        assert_eq!(r["was"], "f29e");
        // A second correction of the same word matches its current text, not the original.
        fix_text(&d, "pA", 2, "$29").unwrap();
        let t = text(&d, "pA").unwrap();
        assert_eq!(t["pages"][0]["text"], "Invoice total $29");
        assert_eq!(t["pages"][0]["corrections"], 2);
        assert_eq!(t["pages"][0]["words"][2]["was"], "f29e", "what the machine read is not thrown away");
        assert_eq!(t["pages"][0]["words"][2]["conf"], 100.0, "a word a person typed is not a guess");
        assert!(t["pages"][0]["stale_corrections"].as_array().unwrap().is_empty());
    }

    #[test]
    fn an_empty_or_unchanged_correction_is_refused() {
        let d = scratch("badfix");
        fixture(&d);
        assert!(fix_text(&d, "pA", 0, "  ").is_err());
        assert!(fix_text(&d, "pA", 0, "Invoice").is_err());
        assert!(fix_text(&d, "pA", 99, "x").unwrap_err().contains("no word 99"));
        // A page that was never recognised says so rather than inventing an empty text layer.
        assert!(fix_text(&d, "pB", 0, "x").unwrap_err().contains("ocr"));
    }

    #[test]
    fn re_running_ocr_keeps_corrections_and_flags_the_ones_that_no_longer_fit() {
        // The reason corrections live in the history and not in the words file. A second recognition
        // pass rewrites the words wholesale; a correction stored alongside them would be gone.
        let d = scratch("reocr");
        fixture(&d);
        fix_text(&d, "pA", 2, "£29").unwrap();
        fix_text(&d, "pA", 1, "subtotal").unwrap();
        // Recognition run again, and it read the third word differently this time.
        words(&d, "pA", &[("Invoice", 97.0), ("total", 95.0), ("F29-e", 34.0)], [100, 140]);
        let t = text(&d, "pA").unwrap();
        let page = &t["pages"][0];
        assert_eq!(page["corrections"], 1, "the correction that still matches is applied");
        assert_eq!(page["text"], "Invoice subtotal F29-e");
        let stale = page["stale_corrections"].as_array().unwrap();
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0]["expected"], "f29e");
        assert_eq!(stale[0]["found"], "F29-e");
    }

    #[test]
    fn moving_a_corner_marks_the_word_positions_stale_without_losing_the_words() {
        let d = scratch("stale");
        fixture(&d);
        // A re-render after a crop change: same page, different pixel dimensions.
        let mut meta = read_meta(&d).unwrap();
        meta.pages[0].size = Some(vec![90, 130]);
        std::fs::write(meta_path(&d), serde_json::to_string(&meta).unwrap()).unwrap();
        let t = text(&d, "pA").unwrap();
        assert_eq!(t["pages"][0]["positions_stale"], true);
        assert_eq!(t["pages"][0]["text"], "Invoice total f29e", "the text is still the text");
        assert_eq!(model(&d).unwrap()["pages"][0]["text"]["stale"], true);
    }

    #[test]
    fn undo_walks_backwards_past_the_things_it_cannot_reverse() {
        let d = scratch("undo");
        fixture(&d);
        let s1 = append(&d, Edit { op: "set".into(), page: "pA".into(),
                                   before: json!({"rotate": 0}), after: json!({"rotate": 90}),
                                   ..Default::default() }).unwrap();
        let s2 = append(&d, Edit { op: "order".into(), before: json!({"order": ["pA", "pB"]}),
                                   after: json!({"order": ["pB", "pA"]}), ..Default::default() }).unwrap();
        // Neither of these is reversible: one is regenerable machine output, the other made a file
        // outside the document.
        append(&d, Edit { op: "ocr".into(), page: "pA".into(), ..Default::default() }).unwrap();
        append(&d, Edit { op: "export".into(), ..Default::default() }).unwrap();

        let h = history(&d);
        let t = next_undo(&h).unwrap();
        assert_eq!(t.seq, s2, "the newest reversible edit, not the newest entry");
        let t = t.clone();
        record_undo(&d, &t, false).unwrap();

        let h = history(&d);
        assert_eq!(next_undo(&h).unwrap().seq, s1, "a second undo carries on backwards");
        assert_eq!(next_redo(&h).unwrap().seq, s2);

        // And the reversing entry describes the world in the same direction as any other entry.
        let rev = h.edits.iter().find(|e| e.undoes == Some(s2)).unwrap();
        assert_eq!(rev.before["order"], json!(["pB", "pA"]));
        assert_eq!(rev.after["order"], json!(["pA", "pB"]));
    }

    #[test]
    fn redo_puts_it_back_and_undo_can_then_be_used_again() {
        let d = scratch("redo");
        fixture(&d);
        let s = append(&d, Edit { op: "set".into(), page: "pA".into(),
                                  before: json!({"mode": "auto"}), after: json!({"mode": "mono"}),
                                  ..Default::default() }).unwrap();
        let e = history(&d).edits.last().unwrap().clone();
        record_undo(&d, &e, false).unwrap();
        let h = history(&d);
        assert!(next_undo(&h).is_none(), "nothing left to undo");
        let r = next_redo(&h).unwrap().clone();
        assert_eq!(r.seq, s);
        record_undo(&d, &r, true).unwrap();
        let h = history(&d);
        assert!(next_redo(&h).is_none(), "the redo consumed it");
        assert_eq!(next_undo(&h).unwrap().seq, s, "and it is undoable again");
    }

    #[test]
    fn an_undone_correction_stops_applying() {
        let d = scratch("undofix");
        fixture(&d);
        fix_text(&d, "pA", 0, "Receipt").unwrap();
        assert_eq!(text(&d, "pA").unwrap()["pages"][0]["text"], "Receipt total f29e");
        let e = history(&d).edits.last().unwrap().clone();
        record_undo(&d, &e, false).unwrap();
        // No file was rewritten to undo this — the correction was only ever a history entry, which is
        // the whole point of keeping it there.
        assert_eq!(text(&d, "pA").unwrap()["pages"][0]["text"], "Invoice total f29e");
    }

    #[test]
    fn an_edit_made_behind_the_daemons_back_is_reported_not_hidden() {
        let d = scratch("gap");
        fixture(&d);
        append(&d, Edit { at: 1000, op: "set".into(), page: "pA".into(), ..Default::default() }).unwrap();
        let mut meta = read_meta(&d).unwrap();
        meta.updated = now() + 60;
        std::fs::write(meta_path(&d), serde_json::to_string(&meta).unwrap()).unwrap();
        let c = check(&d).unwrap();
        assert_eq!(c["history_gap"], true);
        assert_eq!(c["healthy"], false);
    }

    #[test]
    fn a_directory_that_is_not_a_document_says_so() {
        let d = scratch("empty");
        assert!(model(&d).unwrap_err().contains("no document"));
        assert!(history_view(&d).is_err(), "an empty history is not the same as no document");
        assert!(check(&d).is_err());
        // A garbled index is a different complaint from a missing one.
        std::fs::write(meta_path(&d), b"{not json").unwrap();
        assert!(model(&d).unwrap_err().contains("unreadable"));
    }

    #[test]
    fn pages_are_addressable_the_same_three_ways_as_on_the_python_side() {
        let d = scratch("find");
        fixture(&d);
        let meta = read_meta(&d).unwrap();
        assert_eq!(find_page(&meta, "pB").unwrap().0, 1);
        assert_eq!(find_page(&meta, "2").unwrap().0, 1);
        assert_eq!(find_page(&meta, "p").unwrap_err().contains("no page"), true, "an ambiguous prefix is refused");
        assert!(find_page(&meta, "9").is_err());
    }

    #[test]
    fn the_summary_of_an_entry_names_what_changed() {
        let e = Edit {
            seq: 4, at: 1, by: "cli".into(), op: "set".into(), page: "pA1b2c3d4e".into(),
            before: json!({"corners_source": "detected", "rotate": 0, "mode": "auto"}),
            after: json!({"corners_source": "manual", "rotate": 90, "mode": "auto"}),
            ..Default::default()
        };
        let s = e.summary();
        assert!(s.contains("edges detected -> manual"), "{s}");
        assert!(s.contains("rotate 0 -> 90"), "{s}");
        assert!(!s.contains("mode"), "an unchanged field is not reported as a change: {s}");
    }
}
