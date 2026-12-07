//! Multi-page document drafts.
//!
//! A document is several pages whose detected edges are a guess and whose orientation is often
//! wrong, so pages accumulate in a *draft* and nothing becomes a PDF until asked. The alternative —
//! finalising each photo as it lands, which is what the single-shot scanner did — makes every one of
//! those corrections impossible.
//!
//! ## Why this is a thin wrapper around a script
//!
//! The image work lives in `tools/orbit-doc.py` for the same reason the FFT lives in the ambient
//! sidecar (§1.2a): OpenCV, Pillow and tesseract are the right tools and already carry the debugged
//! corner-ordering and EXIF-orientation handling. Reimplementing perspective warping in Rust to avoid
//! a subprocess would be trading working code for new bugs.
//!
//! What lives here is what Rust is better at: knowing where drafts are kept, which device a page came
//! from, and turning the script's JSON into a stable API.
//!
//! ## Reading a document does not go through the script
//!
//! Everything that *changes* a page ends in a perspective warp, so it goes to Python. Everything that
//! only *reads* one now stays here, in [`super::editor`]. That is not tidiness: `orbit-doc.py show`
//! costs **4.7 s** because it imports OpenCV, numpy and Pillow before it can print a JSON file back,
//! and `orbitctl doc list` across the four drafts on this machine measured **8.3 s** — one interpreter
//! start per draft. A UI cannot draw a page list on that, and none of it was image work.
//!
//! ## Every change is recorded
//!
//! Each mutating call appends to the document's edit history before returning. The before-image comes
//! back from the script itself, taken inside its lock, rather than being read here first — a read here
//! would be outside the lock, and a page landing while `orbitctl doc set` runs is exactly the case that
//! already lost three pages of four once.
//!
//! ## Compatibility
//!
//! A `purpose: "scan"` offer *without* a `doc_id` still behaves as it always did — scanned
//! immediately, straight to `~/Downloads/Orbit`. Only an offer carrying a `doc_id` joins a draft. A
//! phone that has not been updated therefore keeps working, and so does the synthetic test peer.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::editor;

/// Where drafts live. Not in `~/Downloads`, because a draft is working state rather than a document
/// the user asked to keep, and a half-corrected page appearing in Downloads is misleading.
fn root() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share")
        });
    base.join("orbit/scans")
}

/// Absolute path of the `orbit-doc.py` helper.
fn script() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    home.join("Documents/Arduino/HomeAutoMay-20260603T132205Z-3-001/HomeAutoMay/tools/orbit-doc.py")
}

/// A document id, reduced to something safe to use as a directory name.
///
/// The id arrives over the wire from the phone, so it is untrusted input that is about to become a
/// path. Anything outside this set is dropped rather than escaped, which cannot produce a traversal
/// no matter what the phone sends.
fn safe_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "doc".to_string()
    } else {
        cleaned
    }
}

pub struct Docs;

impl Docs {
    pub fn dir_for(doc_id: &str) -> PathBuf {
        root().join(safe_id(doc_id))
    }

    /// Run one `orbit-doc.py` subcommand and parse its JSON.
    async fn run(args: &[&str]) -> Result<Value, String> {
        let out = tokio::process::Command::new("python3")
            .arg(script())
            .args(args)
            .output()
            .await
            .map_err(|e| format!("cannot run orbit-doc.py: {e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        // The script prints JSON on both success and handled failure, so parse before judging the
        // exit code: its own error message is more useful than "exited 1".
        match serde_json::from_str::<Value>(stdout.trim()) {
            Ok(v) => {
                if v.get("ok").and_then(Value::as_bool) == Some(false) {
                    Err(v
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("document operation failed")
                        .to_string())
                } else {
                    Ok(v)
                }
            }
            Err(_) => {
                let err = String::from_utf8_lossy(&out.stderr);
                Err(format!(
                    "orbit-doc.py produced no JSON (exit {}): {}",
                    out.status.code().unwrap_or(-1),
                    err.lines().last().unwrap_or("no output").trim()
                ))
            }
        }
    }

    /// Add a received photo as a page of a draft, creating the draft if needed.
    pub async fn add_page(doc_id: &str, image: &Path, label: &str) -> Result<Value, String> {
        let dir = Self::dir_for(doc_id);
        let dir_s = dir.display().to_string();
        let img_s = image.display().to_string();
        let v = Self::run(&["add", &dir_s, &img_s, "--name", label]).await?;
        // `peer`, because a page only ever arrives by the phone sending it.
        Self::journal(
            doc_id,
            "peer",
            "add",
            v["page"].as_str().unwrap_or(""),
            Value::Null,
            serde_json::json!({"label": label, "detected": v["detected"].clone()}),
        );
        Ok(v)
    }

    /// Every draft on disk, newest first.
    ///
    /// Plain file reads, not one subprocess per draft — see the module note for what that cost.
    pub async fn list() -> Vec<Value> {
        let mut out = Vec::new();
        let Ok(mut rd) = tokio::fs::read_dir(root()).await else {
            return out;
        };
        while let Ok(Some(e)) = rd.next_entry().await {
            if !e.path().join("meta.json").exists() {
                continue;
            }
            if let Ok(v) = editor::model(&e.path()) {
                out.push(v);
            }
        }
        out.sort_by_key(|v| std::cmp::Reverse(v.get("created").and_then(Value::as_i64).unwrap_or(0)));
        out
    }

    pub async fn show(doc_id: &str) -> Result<Value, String> {
        editor::model(&Self::dir_for(doc_id))
    }

    /// Append one entry to a document's edit history.
    ///
    /// Failure is swallowed on purpose: the edit has already happened to the document by the time this
    /// runs, so failing the call now would report something that did not go wrong. `editor::record`
    /// logs it, and `orbitctl doc check` shows the gap.
    fn journal(doc_id: &str, by: &str, op: &str, page: &str, before: Value, after: Value) {
        editor::record(&Self::dir_for(doc_id), by, op, page, before, after);
    }

    /// Change one page: corners, rotation, colour mode.
    ///
    /// Empty or absent values leave that aspect alone, so a UI can send just the thing the user
    /// touched instead of having to restate the page's whole state and risk clobbering a
    /// concurrent edit.
    pub async fn set_page(
        doc_id: &str,
        page: &str,
        corners: &str,
        rotate: i32,
        mode: &str,
    ) -> Result<Value, String> {
        let v = Self::set_page_raw(doc_id, page, corners, rotate, mode, "").await?;
        Self::journal(
            doc_id,
            "cli",
            "set",
            v["page"].as_str().unwrap_or(page),
            v["before"].clone(),
            v["after"].clone(),
        );
        Ok(v)
    }

    /// The same edit without the history entry. Undo uses this: the reversal is recorded as its own
    /// entry pointing at what it reverses, so recording it twice would leave the history describing an
    /// edit nobody made.
    ///
    /// `source` overrides the recorded `corners_source` label and is only ever set by undo. `null`
    /// corners are reached two different ways — nothing was detected, or the whole photo was asked for
    /// — and the render is identical either way, so restoring one from the other would silently
    /// relabel the page.
    pub async fn set_page_raw(
        doc_id: &str,
        page: &str,
        corners: &str,
        rotate: i32,
        mode: &str,
        source: &str,
    ) -> Result<Value, String> {
        let dir_s = Self::dir_for(doc_id).display().to_string();
        let rot = rotate.to_string();
        let mut args: Vec<&str> = vec!["set", &dir_s, page];
        match corners {
            "" => {}
            "auto" => args.push("--auto"),
            "full" => args.push("--full"),
            c => {
                args.push("--corners");
                args.push(c);
            }
        }
        // Negative means "not specified". Rotation is genuinely 0-359, so there is no in-range value
        // free to mean absent.
        if rotate >= 0 {
            args.push("--rotate");
            args.push(&rot);
        }
        if !mode.is_empty() {
            args.push("--mode");
            args.push(mode);
        }
        if !source.is_empty() {
            args.push("--source");
            args.push(source);
        }
        Self::run(&args).await
    }

    /// Put a page back to an exact settings snapshot, as taken from the edit history.
    ///
    /// One `set`, not a replay: the snapshot is absolute — corners in original-photo pixels, rotation
    /// measured from the original — so it does not depend on any other page or on the order the edits
    /// happened in.
    pub async fn apply_settings(doc_id: &str, page: &str, s: &Value) -> Result<Value, String> {
        let corners = match s.get("corners") {
            Some(Value::Array(pts)) if pts.len() == 4 => pts
                .iter()
                .map(|p| {
                    format!(
                        "{},{}",
                        p.get(0).and_then(Value::as_f64).unwrap_or(0.0),
                        p.get(1).and_then(Value::as_f64).unwrap_or(0.0)
                    )
                })
                .collect::<Vec<_>>()
                .join(" "),
            // No corners is the uncropped page. `--auto` would re-detect and could land somewhere the
            // user had already rejected, which is not what "put it back" means.
            _ => "full".to_string(),
        };
        let rotate = s.get("rotate").and_then(Value::as_i64).unwrap_or(0) as i32;
        let mode = s.get("mode").and_then(Value::as_str).unwrap_or("auto");
        let source = s.get("corners_source").and_then(Value::as_str).unwrap_or("");
        Self::set_page_raw(doc_id, page, &corners, rotate, mode, source).await
    }

    pub async fn reorder(doc_id: &str, order: &str) -> Result<Value, String> {
        let v = Self::reorder_raw(doc_id, order).await?;
        Self::journal(
            doc_id,
            "cli",
            "order",
            "",
            serde_json::json!({"order": v["before"].clone()}),
            serde_json::json!({"order": v["order"].clone()}),
        );
        Ok(v)
    }

    pub async fn reorder_raw(doc_id: &str, order: &str) -> Result<Value, String> {
        let dir_s = Self::dir_for(doc_id).display().to_string();
        Self::run(&["order", &dir_s, order]).await
    }

    pub async fn remove_page(doc_id: &str, page: &str) -> Result<Value, String> {
        let v = Self::remove_page_raw(doc_id, page).await?;
        Self::journal(
            doc_id,
            "cli",
            "remove",
            v["removed"].as_str().unwrap_or(page),
            // The whole record, because that is what putting the page back needs: which file was the
            // photo, which corners it had, and the position it sat at.
            v["record"].clone(),
            serde_json::json!({"at": v["at"].clone()}),
        );
        Ok(v)
    }

    pub async fn remove_page_raw(doc_id: &str, page: &str) -> Result<Value, String> {
        let dir_s = Self::dir_for(doc_id).display().to_string();
        Self::run(&["remove", &dir_s, page]).await
    }

    /// Put a removed page back where it was.
    ///
    /// Possible at all because `remove` never deleted the files and now keeps the record too. Reachable
    /// on its own as well as through undo, because a page removed by mistake is often noticed several
    /// edits later, and undoing four good edits to recover it is not a fix.
    pub async fn restore_page(doc_id: &str, page: &str) -> Result<Value, String> {
        let v = Self::restore_page_raw(doc_id, page, -1).await?;
        Self::journal(
            doc_id,
            "cli",
            "restore",
            v["restored"].as_str().unwrap_or(page),
            Value::Null,
            serde_json::json!({"at": v["at"].clone()}),
        );
        Ok(v)
    }

    pub async fn restore_page_raw(doc_id: &str, page: &str, at: i64) -> Result<Value, String> {
        let dir_s = Self::dir_for(doc_id).display().to_string();
        let at_s = at.to_string();
        let mut args: Vec<&str> = vec!["restore", &dir_s, page];
        if at >= 0 {
            args.push("--at");
            args.push(&at_s);
        }
        Self::run(&args).await
    }

    /// Recognise the text on one page or all of them, keeping the word positions.
    ///
    /// `force` re-runs a page that already has text. Off by default because recognition is the
    /// expensive operation here — measured ~5 s a page including the upscale — and because re-running
    /// it is the thing that puts corrections at risk of going stale.
    pub async fn ocr(doc_id: &str, page: &str, force: bool) -> Result<Value, String> {
        let dir_s = Self::dir_for(doc_id).display().to_string();
        let mut args: Vec<&str> = vec!["ocr", &dir_s];
        if !page.is_empty() {
            args.push("--page");
            args.push(page);
        }
        if force {
            args.push("--force");
        }
        let v = Self::run(&args).await?;
        for p in v["pages"].as_array().cloned().unwrap_or_default() {
            // Cached pages did no work, so recording them would fill the history with entries for
            // nothing happening.
            if p["cached"].as_bool().unwrap_or(false) || p["error"].is_string() {
                continue;
            }
            Self::journal(
                doc_id,
                "cli",
                "ocr",
                p["page"].as_str().unwrap_or(""),
                Value::Null,
                serde_json::json!({
                    "words": p["words"].clone(),
                    "mean_confidence": p["mean_confidence"].clone(),
                    "trustworthy": p["trustworthy"].clone(),
                }),
            );
        }
        Ok(v)
    }

    /// Render the draft to a single PDF in `~/Downloads/Orbit`.
    ///
    /// `ocr` is opt-in. It costs a tesseract run plus an upscale per page and is rarely wanted; it is
    /// also untrustworthy on handwriting, where measured mean per-word confidence was 37 against 96
    /// for print, so the script declines to embed a text layer it does not believe in.
    pub async fn finalise(doc_id: &str, name: &str, ocr: bool) -> Result<Value, String> {
        let dir_s = Self::dir_for(doc_id).display().to_string();
        let stem: String = if name.trim().is_empty() {
            format!("document-{}", safe_id(doc_id))
        } else {
            name.chars()
                .filter(|c| c.is_alphanumeric() || " -_.".contains(*c))
                .collect::<String>()
                .trim()
                .to_string()
        };
        let stem = if stem.is_empty() {
            format!("document-{}", safe_id(doc_id))
        } else {
            stem
        };
        let file = if stem.to_lowercase().ends_with(".pdf") {
            stem
        } else {
            format!("{stem}.pdf")
        };
        // Never over the top of an existing file. The name comes from the phone, so `Scan.pdf` finalised
        // twice — or a peer simply picking a name that is already there — silently replaced whatever was
        // in the destination. `unique_in` appends `-1`, `-2`, … instead.
        //
        // The characters were already filtered above, so this cannot escape the directory; what it could
        // do was destroy something.
        let dest = crate::plugin::filetransfer::default_dest();
        let out = crate::plugin::filetransfer::unique_in(&dest, std::ffi::OsStr::new(&file));
        tokio::fs::create_dir_all(out.parent().unwrap_or(Path::new("/")))
            .await
            .ok();
        let out_s = out.display().to_string();
        let mut args: Vec<&str> = vec!["finalise", &dir_s, "--out", &out_s];
        if ocr {
            args.push("--ocr");
        }
        let v = Self::run(&args).await?;
        // `daemon`, not `cli` or `peer`: finishing is reached from the CLI and from a `doc_finish` sent
        // by the phone through the same entry point, and this does not know which. Recorded honestly
        // rather than guessed.
        Self::journal(
            doc_id,
            "daemon",
            "export",
            "",
            Value::Null,
            serde_json::json!({
                "format": "pdf", "out": v["out"].clone(), "bytes": v["bytes"].clone(),
                "pages": v["pages"].clone(), "text_layer": v["text_layer"].clone(),
            }),
        );
        Ok(v)
    }

    pub async fn discard(doc_id: &str) -> Result<Value, String> {
        let dir_s = Self::dir_for(doc_id).display().to_string();
        Self::run(&["discard", &dir_s]).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostile_doc_id_cannot_escape_the_draft_root() {
        // The id comes off the wire, so this is the case that matters.
        assert_eq!(safe_id("../../etc/passwd"), "etcpasswd");
        assert_eq!(safe_id("/absolute"), "absolute");
        assert_eq!(safe_id("..").as_str(), "doc");
        assert_eq!(safe_id(""), "doc");
        assert!(Docs::dir_for("../../..").starts_with(root()));
    }

    #[test]
    fn ordinary_ids_survive_intact() {
        assert_eq!(safe_id("scan-2026_08_19-a1b2"), "scan-2026_08_19-a1b2");
    }

    #[test]
    fn a_very_long_id_is_truncated_rather_than_rejected() {
        let long = "a".repeat(500);
        assert_eq!(safe_id(&long).len(), 64);
    }
}
