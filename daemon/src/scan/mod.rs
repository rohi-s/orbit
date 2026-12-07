//! Document scanning beyond a single photo.
//!
//! The one-shot path still lives in the file-transfer plugin, because a lone photo scanned on arrival
//! needs no state. This module is for the part that does: a multi-page draft that can be corrected
//! before it becomes a PDF.
//!
//! Split in two on purpose. `doc` is the *operations* — the things that change a document, all of which
//! end in image work and therefore in a subprocess. `editor` is the document *itself* — the typed model
//! read off disk, its edit history, and the recognised text with the position of every word. The visual
//! editor is a front end onto `editor`'s model driving `doc`'s operations, and needs to add nothing of
//! its own; that is why both exist and are tested before any window does.

pub mod doc;
pub mod editor;
