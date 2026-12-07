#!/usr/bin/env python3
"""Multi-page document drafts: capture on the phone, correct on the laptop, one PDF out.

    orbit-doc.py init     <dir>
    orbit-doc.py add      <dir> <image> [--name LABEL]
    orbit-doc.py set      <dir> <page> [--corners "x,y x,y x,y x,y" | --auto | --full]
                                       [--rotate 0|90|180|270] [--mode auto|colour|grey|mono]
    orbit-doc.py order    <dir> <page,page,...>
    orbit-doc.py remove   <dir> <page>
    orbit-doc.py restore  <dir> <page> [--at N]
    orbit-doc.py ocr      <dir> [--page P] [--force]
    orbit-doc.py show     <dir>
    orbit-doc.py finalise <dir> --out FILE.pdf [--ocr] [--no-text-layer]
    orbit-doc.py discard  <dir>

Every command prints one JSON object on stdout. Nothing is interactive, so the whole thing is
scriptable and testable without a UI — which is the point: the visual editor, when it arrives, is a
front end onto exactly these operations and gets to add no behaviour of its own.

WHY A DRAFT AT ALL
------------------
The single-shot scanner was wrong about the shape of the task. A real document is several pages, its
detected edges are a *guess* that is sometimes wrong, and the page you photographed in a hurry is
sideways. Committing to a finished PDF at the moment a photo lands makes every one of those
unfixable, so pages accumulate in a draft and nothing is final until asked.

Pages arrive one at a time, as they are photographed, rather than as a batch at the end. That is
deliberate: the transfer overlaps the capture, so a ten-page document does not end with a ten-page
wait.

COORDINATES
-----------
`corners` are in **original photo pixels**, top-left origin, given as four `x,y` pairs. They are
re-ordered internally, so a UI may hand them back in whatever order the user dragged them. Storing
them against the original means every edit is non-destructive: the original photo is never modified,
and re-rendering from different corners always starts from full resolution rather than from an
already-cropped image.

THE TEXT LAYER IS EARNED, NOT ASSUMED
-------------------------------------
OCR is only embedded when it is worth embedding. Measured on real input: a printed page scores a mean
per-word confidence of **95.9**, while a page of handwritten notes scores **37.0** and produces text
like `"Poo fr29-e Lo SMe j /2o vice"`. Embedding that is worse than embedding nothing — a search finds
nothing, and the noise silently contaminates copy-paste. So below `MIN_OCR_CONFIDENCE` the page is
still saved, the confidence is reported, and the text layer is left out.
"""
import argparse
import contextlib
import csv
import fcntl
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import time
import uuid
from pathlib import Path

import numpy as np
from PIL import Image, ImageOps

# The corner finding, warping and enhancement already exist and are already debugged — notably the
# corner *ordering*, which was once responsible for producing 180-degree-rotated transposed scans.
# Importing by path because the filename has a hyphen in it.
_spec = importlib.util.spec_from_file_location(
    "orbit_scan", str(Path(__file__).resolve().parent / "orbit-scan.py")
)
_scan = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_scan)

META = "meta.json"

# Below this mean per-word confidence, the OCR text is not embedded. See the module docstring: 37 for
# handwriting versus 96 for print, so this sits in the empty space between them rather than being
# picked for roundness.
MIN_OCR_CONFIDENCE = 65.0

# Long edge of the page previews handed to a UI. Big enough to place corners accurately by eye, small
# enough that a twenty-page draft is not a hundred megabytes of PNG.
PREVIEW_LONG_EDGE = 1400
THUMB_LONG_EDGE = 320

A4_LONG_IN = 11.69


# ---------------------------------------------------------------------------
# Draft state
# ---------------------------------------------------------------------------

@contextlib.contextmanager
def locked(d: Path):
    """Hold an exclusive lock on a draft for a whole read-modify-write cycle.

    Not optional. Pages of one document arrive over the network at the same time and each `add` is a
    separate process, so without this they all read the same `meta.json`, each append their own page,
    and each write it back: four pages arrive and the draft ends up with one. That is exactly what
    happened — four transfers completed, four notifications said "1 page received", and the draft held
    a single page.

    An OS-level lock rather than a mutex inside the daemon, because the daemon is not the only writer:
    `orbitctl doc set` is another process entirely and may run while a page is landing.
    """
    d.mkdir(parents=True, exist_ok=True)
    lock = d / ".lock"
    with open(lock, "w") as f:
        fcntl.flock(f.fileno(), fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(f.fileno(), fcntl.LOCK_UN)


def load(d: Path) -> dict:
    p = d / META
    if not p.exists():
        raise SystemExit(json.dumps({"ok": False, "error": f"no draft at {d}"}))
    return json.loads(p.read_text())


def save(d: Path, meta: dict) -> None:
    meta["updated"] = int(time.time())
    # Written via a temporary file and renamed. A draft's index is the only record of which photo is
    # which page, and a half-written meta.json would lose the whole document, not one field.
    tmp = d / (META + ".tmp")
    tmp.write_text(json.dumps(meta, indent=1))
    tmp.replace(d / META)


def page_of(meta: dict, ref: str) -> dict:
    """Find a page by id, by short id prefix, or by 1-based position."""
    for p in meta["pages"]:
        if p["id"] == ref:
            return p
    matches = [p for p in meta["pages"] if p["id"].startswith(ref)]
    if len(matches) == 1:
        return matches[0]
    if ref.isdigit():
        i = int(ref) - 1
        if 0 <= i < len(meta["pages"]):
            return meta["pages"][i]
    raise SystemExit(json.dumps({
        "ok": False,
        "error": f"no page '{ref}'; have {[p['id'][:8] for p in meta['pages']]}",
    }))


def page_settings(p: dict) -> dict:
    """The part of a page that `set` can change, as a snapshot.

    This is what the edit history stores as an operation's before-image, and it is chosen to be
    *absolute*: corners are original-photo pixels and rotation is measured from the original, so
    putting a page back needs nothing except this dict — not the other pages, not the order the edits
    happened in, and not a re-derivation. Undo is therefore one `set`, not a replay.
    """
    return {"corners": p.get("corners"), "corners_source": p.get("corners_source"),
            "rotate": p.get("rotate", 0), "mode": p.get("mode", "auto")}


def write_json(path: Path, obj) -> None:
    """Write a sidecar via a temporary file and a rename.

    Same reasoning as `save`: a half-written words file read back as JSON is not a partial text layer,
    it is a parse error, and the page then looks like it was never OCR'd at all.
    """
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(json.dumps(obj, indent=1))
    tmp.replace(path)


# ---------------------------------------------------------------------------
# Rendering
# ---------------------------------------------------------------------------

def load_orig(path: Path) -> Image.Image:
    """Open a captured photo upright, in RGB.

    Every read of an original goes through here, and that is the whole point. A phone photo is stored
    in the sensor's orientation with an EXIF tag saying how to turn it — these came off the phone as
    4000x3000 with orientation 6, meaning they are really 3000x4000 portrait. Opening one without
    applying that tag yields a page rotated 90 degrees, and the corner detector duly finds a perfectly
    good *landscape* page.

    Applying it in one place also removes an ambiguity that would otherwise poison the stored corners:
    `corners` are in upright-original pixels, always, so a UI that hands back coordinates measured
    against a preview never has to ask which way the original was stored.
    """
    if not path.exists():
        # A draft is a directory of files, so anything can delete one — a cleanup script, a user
        # tidying ~/.local/share, a full disk that failed a copy. Every re-render starts from the
        # original by design, so once it is gone the page's geometry is frozen: the render it already
        # has is still exportable, but no new one can be produced. Said here, once, because every read
        # of an original goes through this function.
        raise SystemExit(json.dumps({"ok": False, "error": (
            f"the source photo {path.name} is gone from the draft; this page can no longer be "
            "re-rendered, only exported from the render it already has")}))
    return ImageOps.exif_transpose(Image.open(path)).convert("RGB")


def detect(img: Image.Image):
    """Best-effort corners for a photo as `((4,2) array or None, detector_name)`.

    The finders' own contract is `(corners_or_None, detector)` and they already apply
    `order_corners`, so nothing is re-ordered here. Two attempts: OpenCV's contour finder when it is
    available, then the numpy fallback, because "OpenCV is installed" and "OpenCV found a page" are
    different things and falling back on the second is free.
    """
    corners, detector = (_scan.find_corners_cv2(img) if _scan.HAVE_CV2
                         else _scan.find_corners_numpy(img))
    if corners is None and _scan.HAVE_CV2:
        corners, detector = _scan.find_corners_numpy(img)
    if corners is not None:
        # A detection has to look like a page before it is trusted. Measured on real captures: three
        # pages whose automatic crops were unreadable fragments while the uncropped images were
        # perfectly legible, because two had been photographed with the page edges outside the frame.
        # An uncropped page is a usable scan; a confidently mis-cropped one has thrown information away.
        ok, why = _scan.plausible_page(corners, img.size)
        if not ok:
            return None, f"{detector} (rejected: {why})"
    return corners, detector


def render_page(d: Path, page: dict) -> dict:
    """Produce the corrected page image, a preview and a thumbnail from current settings.

    Always from the original photo. Re-rendering after an edit must not compound the previous
    render's cropping and contrast, or repeatedly nudging a corner would slowly destroy the page.
    """
    orig = load_orig(d / page["orig"])

    corners = page.get("corners")
    if corners:
        # Ordered again on the way in: corners edited by hand arrive in whatever order they were
        # dragged, and order_corners is idempotent so ordering already-ordered corners is harmless.
        out = _scan.warp(orig, _scan.order_corners(np.asarray(corners, dtype=np.float32)))
    else:
        out = orig

    rot = int(page.get("rotate", 0)) % 360
    if rot:
        # expand=True so a 90-degree turn does not crop the page to the old aspect ratio.
        out = out.rotate(-rot, expand=True, resample=Image.BICUBIC)

    out = _scan.enhance(out, page.get("mode", "auto"))

    name = page["id"]
    page_path = f"{name}.page.png"
    out.save(d / page_path)

    prev = out.copy()
    prev.thumbnail((PREVIEW_LONG_EDGE, PREVIEW_LONG_EDGE), Image.LANCZOS)
    prev.save(d / f"{name}.preview.png")

    th = out.copy()
    th.thumbnail((THUMB_LONG_EDGE, THUMB_LONG_EDGE), Image.LANCZOS)
    th.save(d / f"{name}.thumb.png")

    page["page"] = page_path
    page["preview"] = f"{name}.preview.png"
    page["thumb"] = f"{name}.thumb.png"
    page["size"] = list(out.size)
    return page


def ocr_page(path: Path, tmp: Path):
    """Return (text, mean_confidence, words). Confidence is None when nothing was read.

    Runs on an upscaled copy for the reason documented in orbit-scan.py: tesseract's layout analysis
    degrades sharply below roughly 150 DPI, and a page saved at its own pixel size often lands there.
    """
    src = path
    im = Image.open(path)
    short = min(im.size)
    if short < 1700:
        factor = min(3.0, 1700.0 / short)
        big = im.resize((int(im.width * factor), int(im.height * factor)), Image.LANCZOS)
        src = tmp / (path.stem + ".ocr.png")
        big.save(src, dpi=(300, 300))

    base = tmp / (path.stem + ".tsv-out")
    r = subprocess.run(["tesseract", str(src), str(base), "--dpi", "300", "tsv"],
                       capture_output=True, text=True, timeout=180)
    tsv = Path(str(base) + ".tsv")
    if r.returncode != 0 or not tsv.exists():
        return "", None, 0
    words, confs = [], []
    with tsv.open() as f:
        for row in csv.DictReader(f, delimiter="\t", quoting=csv.QUOTE_NONE):
            t = (row.get("text") or "").strip()
            try:
                c = float(row.get("conf", -1))
            except ValueError:
                continue
            if t and c >= 0:
                words.append(t)
                confs.append(c)
    if not confs:
        return "", None, 0
    return " ".join(words), sum(confs) / len(confs), len(words)


def ocr_words(path: Path, tmp: Path):
    """Recognised words *with their boxes*, in the rendered page's own pixels.

    `ocr_page` above throws the geometry away because a PDF text layer does not need it. An editor
    does: a word the user wants to correct has to be findable on the page, and a word with no position
    can only be presented as a wall of text. Same tesseract run either way, so the positions were
    always there to be kept.

    Boxes come back in the *upscaled* image's coordinates, so they are divided by the upscale factor
    to land back in render pixels — the space the preview and thumbnail are scaled from, which is the
    one a UI can map without knowing anything about OCR.
    """
    im = Image.open(path)
    space = list(im.size)
    src, factor = path, 1.0
    short = min(im.size)
    if short < 1700:
        # Same threshold and reason as `ocr_page`: tesseract's layout analysis falls apart below
        # roughly 150 DPI, and a page saved at its own pixel size often lands there.
        factor = min(3.0, 1700.0 / short)
        big = im.resize((int(im.width * factor), int(im.height * factor)), Image.LANCZOS)
        src = tmp / (path.stem + ".ocr.png")
        big.save(src, dpi=(300, 300))

    base = tmp / (path.stem + ".words")
    r = subprocess.run(["tesseract", str(src), str(base), "--dpi", "300", "tsv"],
                       capture_output=True, text=True, timeout=180)
    tsv = Path(str(base) + ".tsv")
    if r.returncode != 0 or not tsv.exists():
        return [], None, space, (r.stderr or "tesseract failed").strip()[:160]

    words, confs = [], []
    with tsv.open() as f:
        for row in csv.DictReader(f, delimiter="\t", quoting=csv.QUOTE_NONE):
            t = (row.get("text") or "").strip()
            try:
                c = float(row.get("conf", -1))
                left, top = int(row["left"]), int(row["top"])
                w, h = int(row["width"]), int(row["height"])
            except (ValueError, KeyError, TypeError):
                continue
            if not t or c < 0:
                continue
            words.append({
                "i": len(words), "text": t, "conf": round(c, 1),
                "box": [int(left / factor), int(top / factor),
                        int(w / factor), int(h / factor)],
                "block": int(row.get("block_num") or 0),
                "line": int(row.get("line_num") or 0),
            })
            confs.append(c)
    mean = round(sum(confs) / len(confs), 1) if confs else None
    return words, mean, space, None


# ---------------------------------------------------------------------------
# Commands
# ---------------------------------------------------------------------------

def cmd_init(a):
    d = Path(a.dir)
    d.mkdir(parents=True, exist_ok=True)
    if (d / META).exists():
        return {"ok": True, "already": True, **load(d)}
    meta = {"id": uuid.uuid4().hex[:12], "created": int(time.time()),
            "name": a.name or "", "pages": []}
    save(d, meta)
    return {"ok": True, **meta}


def cmd_add(a):
    with locked(Path(a.dir)):
        d = Path(a.dir)
        if not (d / META).exists():
            d.mkdir(parents=True, exist_ok=True)
            save(d, {"id": uuid.uuid4().hex[:12], "created": int(time.time()),
                     "name": "", "pages": []})
        meta = load(d)
        src = Path(a.image)
        if not src.exists():
            return {"ok": False, "error": f"no such image: {src}"}

        pid = "p" + uuid.uuid4().hex[:10]
        ext = src.suffix.lower() or ".jpg"
        orig = f"{pid}.orig{ext}"
        shutil.copy(src, d / orig)

        img = load_orig(d / orig)
        found, detector = detect(img)
        page = {
            "id": pid,
            "orig": orig,
            "label": a.name or src.name,
            "added": int(time.time()),
            "corners": [[float(x), float(y)] for x, y in found] if found is not None else None,
            "corners_source": "detected" if found is not None else "none",
            "detector": detector,
            # The space `corners` are expressed in. Reported so a UI can scale preview coordinates back
            # without guessing, and so the EXIF question never has to be asked twice.
            "orig_size": list(img.size),
            "rotate": 0,
            "mode": "auto",
        }
        render_page(d, page)
        meta["pages"].append(page)
        save(d, meta)
        return {"ok": True, "doc": meta["id"], "page": pid, "pages": len(meta["pages"]),
                "detected": found is not None,
                # Said plainly, because an undetected page is the case a person has to fix by hand and
                # the only clue otherwise is a preview that looks like the original photo.
                "note": None if found is not None else
                        "no page outline found — the preview is the uncropped photo; set corners by hand"}


def parse_corners(text: str):
    pts = []
    for tok in text.replace(";", " ").split():
        x, _, y = tok.partition(",")
        pts.append([float(x), float(y)])
    if len(pts) != 4:
        raise SystemExit(json.dumps({"ok": False,
                                     "error": f"corners needs exactly 4 x,y pairs, got {len(pts)}"}))
    return pts


def cmd_set(a):
    with locked(Path(a.dir)):
        d = Path(a.dir)
        meta = load(d)
        page = page_of(meta, a.page)
        # Taken inside the lock, and returned to the caller, so the edit history's before-image is the
        # state this edit actually replaced. Reading it in the caller instead would be a read outside
        # the lock, and `orbitctl doc set` running while a page lands is exactly when that goes wrong.
        before = page_settings(page)

        if a.corners:
            page["corners"] = parse_corners(a.corners)
            page["corners_source"] = "manual"
        elif a.auto:
            img = load_orig(d / page["orig"])
            found, detector = detect(img)
            page["corners"] = [[float(x), float(y)] for x, y in found] if found is not None else None
            page["corners_source"] = "detected" if found is not None else "none"
            page["detector"] = detector
        elif a.full:
            # The whole photo, no cropping. The honest choice when a page fills the frame and detection
            # keeps clipping its edges.
            page["corners"] = None
            page["corners_source"] = "full-page"

        if a.rotate is not None:
            if a.rotate % 90 != 0:
                return {"ok": False, "error": "rotate must be a multiple of 90"}
            page["rotate"] = a.rotate % 360
        if a.mode:
            page["mode"] = a.mode
        if a.source:
            # Only undo passes this. `corners: null` is reached two different ways — nothing was
            # detected, or the user explicitly asked for the whole photo — and the render is identical
            # either way, so restoring one from the other would otherwise silently relabel the page.
            page["corners_source"] = a.source

        render_page(d, page)
        save(d, meta)
        return {"ok": True, "page": page["id"], "corners_source": page["corners_source"],
                "rotate": page["rotate"], "mode": page["mode"], "size": page["size"],
                "before": before, "after": page_settings(page)}


def cmd_order(a):
    with locked(Path(a.dir)):
        d = Path(a.dir)
        meta = load(d)
        before = [p["id"] for p in meta["pages"]]
        wanted = [r for r in a.pages.replace(";", ",").split(",") if r.strip()]
        ordered = [page_of(meta, r) for r in wanted]
        ids = {p["id"] for p in ordered}
        if len(ids) != len(ordered):
            return {"ok": False, "error": "the same page appears twice in the order"}
        # Anything not named keeps its relative position at the end, rather than being dropped. Silently
        # losing a page because it was left out of a list is not a reasonable reading of "reorder".
        rest = [p for p in meta["pages"] if p["id"] not in ids]
        meta["pages"] = ordered + rest
        save(d, meta)
        return {"ok": True, "order": [p["id"] for p in meta["pages"]],
                "before": before, "kept_at_end": [p["id"] for p in rest]}


def cmd_remove(a):
    with locked(Path(a.dir)):
        d = Path(a.dir)
        meta = load(d)
        page = page_of(meta, a.page)
        at = [i for i, x in enumerate(meta["pages"]) if x["id"] == page["id"]][0]
        meta["pages"] = [p for p in meta["pages"] if p["id"] != page["id"]]
        # The files stay, and now so does the page's *record*. Keeping the files was always the intent
        # — "an accidental remove should be recoverable" — but nothing could actually recover one,
        # because the only thing that knew which file was which page, which corners it had and where it
        # sat in the order was the record that got dropped. It moves to `removed` instead, carrying the
        # position it held, and `restore` puts it back.
        page = dict(page, removed_at=at, removed_when=int(time.time()))
        meta.setdefault("removed", []).append(page)
        save(d, meta)
        return {"ok": True, "removed": page["id"], "at": at, "pages": len(meta["pages"]),
                "record": page,
                "note": "recoverable with `restore` until the draft is discarded"}


def cmd_restore(a):
    with locked(Path(a.dir)):
        d = Path(a.dir)
        meta = load(d)
        removed = meta.get("removed", [])
        match = [p for p in removed
                 if p["id"] == a.page or p["id"].startswith(a.page)]
        if not match:
            return {"ok": False, "error": f"no removed page '{a.page}'; have "
                                          f"{[p['id'][:8] for p in removed]}"}
        page = match[0]
        if any(p["id"] == page["id"] for p in meta["pages"]):
            return {"ok": False, "error": f"page {page['id']} is already in the document"}
        # Back where it was, not at the end. A page removed by accident was in a place, and putting it
        # back somewhere else means a second edit to fix the order.
        at = a.at if a.at is not None else page.get("removed_at", len(meta["pages"]))
        at = max(0, min(int(at), len(meta["pages"])))
        page = {k: v for k, v in page.items() if k not in ("removed_at", "removed_when")}
        meta["pages"].insert(at, page)
        meta["removed"] = [p for p in removed if p["id"] != page["id"]]
        # The render was never deleted, so nothing is recomputed here. If it *is* missing — someone
        # tidied the directory — re-render, which needs the original and says so if it is gone too.
        if not (d / page.get("page", "")).exists():
            render_page(d, page)
        save(d, meta)
        return {"ok": True, "restored": page["id"], "at": at, "pages": len(meta["pages"])}


def cmd_ocr(a):
    """Recognise text on the pages, keeping the word positions.

    Deliberately separate from `finalise`. Finalise's OCR is a means to a PDF text layer and is
    discarded afterwards; this one is the document's own text — inspectable, correctable, and
    exportable without producing a PDF at all. It is also the only way to get text out of a page whose
    confidence is too low for a text layer, which is the case where reading what tesseract *thought*
    it saw is most useful.
    """
    with locked(Path(a.dir)):
        d = Path(a.dir)
        meta = load(d)
        targets = [page_of(meta, a.page)] if a.page else list(meta["pages"])
        if not targets:
            return {"ok": False, "error": "the draft has no pages"}
        tmp = d / "_ocr"
        if tmp.exists():
            shutil.rmtree(tmp)
        tmp.mkdir(parents=True, exist_ok=True)
        out = []
        try:
            for pg in targets:
                sidecar = d / f"{pg['id']}.words.json"
                if sidecar.exists() and not a.force:
                    have = json.loads(sidecar.read_text())
                    out.append({"page": pg["id"], "cached": True,
                                "words": len(have.get("words", [])),
                                "mean_confidence": have.get("mean_confidence")})
                    continue
                img = d / pg.get("page", "")
                if not img.exists():
                    if not (d / pg["orig"]).exists():
                        out.append({"page": pg["id"], "error": "no render and no source photo"})
                        continue
                    render_page(d, pg)
                    img = d / pg["page"]
                words, mean, space, err = ocr_words(img, tmp)
                if err:
                    out.append({"page": pg["id"], "error": err})
                    continue
                write_json(sidecar, {
                    "page": pg["id"], "at": int(time.time()),
                    "engine": "tesseract", "mean_confidence": mean,
                    # The space the boxes are in. Recorded rather than implied, because the render is
                    # re-made at a different size every time the corners move, and a box measured
                    # against a render that no longer exists would be placed on the wrong pixels.
                    "space": space, "words": words,
                })
                out.append({"page": pg["id"], "words": len(words), "mean_confidence": mean,
                            "trustworthy": mean is not None and mean >= MIN_OCR_CONFIDENCE})
        finally:
            shutil.rmtree(tmp, ignore_errors=True)
        save(d, meta)
        return {"ok": True, "pages": out, "floor": MIN_OCR_CONFIDENCE}


def cmd_show(a):
    d = Path(a.dir)
    meta = load(d)
    return {"ok": True,
            # The name of the draft's directory: this is the id `show`, `set`, `finish` and the rest
            # all take, so it is what gets reported. `internal_id` is kept only because it is what the
            # draft was stamped with at creation.
            "id": d.name,
            "internal_id": meta["id"],
            "name": meta.get("name", ""),
            "created": meta["created"], "dir": str(d),
            "pages": [{
                "n": i + 1, "id": p["id"], "label": p.get("label", ""),
                "corners_source": p.get("corners_source"), "corners": p.get("corners"),
                "rotate": p.get("rotate", 0), "mode": p.get("mode", "auto"),
                "size": p.get("size"), "orig_size": p.get("orig_size"),
                "preview": p.get("preview"), "thumb": p.get("thumb"),
            } for i, p in enumerate(meta["pages"])]}


def cmd_finalise(a):
    with locked(Path(a.dir)):
        d = Path(a.dir)
        meta = load(d)
        if not meta["pages"]:
            return {"ok": False, "error": "the draft has no pages"}
        out = Path(a.out).expanduser()
        out.parent.mkdir(parents=True, exist_ok=True)
        tmp = d / "_finalise"
        if tmp.exists():
            shutil.rmtree(tmp)
        tmp.mkdir()

        per_page, pdf_parts = [], []
        text_layer = False
        try:
            for i, p in enumerate(meta["pages"]):
                img_path = d / p["page"]
                if not img_path.exists():
                    if not (d / p["orig"]).exists():
                        # Both files gone. The alternative was a traceback and no JSON at all, which
                        # reached the caller as "orbit-doc.py produced no JSON". Worth being explicit
                        # rather than skipping the page: a four-page draft quietly exporting three
                        # pages is the failure nobody notices until the PDF is filed.
                        return {"ok": False, "error": (
                            f"page {i + 1} ({p['id']}): neither its render nor its source photo "
                            f"{p['orig']} is on disk, so it cannot be exported. Remove the page to "
                            "export the rest.")}
                    render_page(d, p)
                info = {"n": i + 1, "id": p["id"], "mode": p.get("mode"),
                        "rotate": p.get("rotate", 0), "cropped": bool(p.get("corners"))}

                if a.ocr:
                    text, conf, words = ocr_page(img_path, tmp)
                    info["words"] = words
                    info["ocr_confidence"] = None if conf is None else round(conf, 1)
                    info["text"] = text
                    good = conf is not None and conf >= MIN_OCR_CONFIDENCE and words > 0
                    info["text_layer"] = bool(good and not a.no_text_layer)
                    if info["text_layer"]:
                        # Page geometry: long edge at A4 height. The DPI must be scaled by whatever
                        # upscaling OCR did, or tesseract sizes the page from the enlarged pixel count
                        # and the result comes out physically smaller than intended.
                        im = Image.open(img_path)
                        base_dpi = max(im.size) / A4_LONG_IN
                        ocr_src = img_path
                        factor = 1.0
                        short = min(im.size)
                        if short < 1700:
                            factor = min(3.0, 1700.0 / short)
                            big = im.resize((int(im.width * factor), int(im.height * factor)),
                                            Image.LANCZOS)
                            ocr_src = tmp / (p["id"] + ".ocr.png")
                            big.save(ocr_src, dpi=(300, 300))
                        base = tmp / f"page{i:03d}"
                        r = subprocess.run(
                            ["tesseract", str(ocr_src), str(base),
                             "--dpi", str(int(round(base_dpi * factor))), "pdf"],
                            capture_output=True, text=True, timeout=300)
                        if r.returncode == 0 and Path(str(base) + ".pdf").exists():
                            pdf_parts.append(Path(str(base) + ".pdf"))
                            text_layer = True
                        else:
                            info["text_layer"] = False
                            info["pdf_error"] = (r.stderr or "tesseract pdf failed").strip()[:160]
                    elif conf is not None:
                        info["text_layer_skipped"] = (
                            f"mean OCR confidence {conf:.0f} is below {MIN_OCR_CONFIDENCE:.0f}; "
                            "embedding this text would make the PDF searchable for nonsense")
                per_page.append(info)

            if pdf_parts and len(pdf_parts) == len(meta["pages"]):
                if len(pdf_parts) == 1:
                    shutil.copy(pdf_parts[0], out)
                else:
                    r = subprocess.run(["pdfunite", *[str(x) for x in pdf_parts], str(out)],
                                       capture_output=True, text=True, timeout=180)
                    if r.returncode != 0:
                        return {"ok": False,
                                "error": f"pdfunite failed: {(r.stderr or '').strip()[:200]}"}
            else:
                # Image-only PDF. Taken whenever *any* page failed to produce a searchable page, because
                # a document where only some pages are searchable is a trap: a search that misses page 3
                # reads as "not in this document".
                text_layer = False
                pages = [Image.open(d / p["page"]).convert("RGB") for p in meta["pages"]]
                dpis = [max(im.size) / A4_LONG_IN for im in pages]
                pages[0].save(out, "PDF", save_all=True, append_images=pages[1:],
                              resolution=dpis[0])
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

        meta["finalised"] = {"at": int(time.time()), "out": str(out)}
        save(d, meta)
        return {"ok": True, "out": str(out), "pages": len(meta["pages"]),
                "bytes": out.stat().st_size if out.exists() else 0,
                "text_layer": text_layer, "page_detail": per_page}


def cmd_discard(a):
    d = Path(a.dir)
    if not (d / META).exists():
        return {"ok": False, "error": f"no draft at {d}"}
    meta = load(d)
    shutil.rmtree(d, ignore_errors=True)
    return {"ok": True, "discarded": meta["id"]}


def main() -> int:
    ap = argparse.ArgumentParser(add_help=True)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("init"); p.add_argument("dir"); p.add_argument("--name", default="")
    p = sub.add_parser("add"); p.add_argument("dir"); p.add_argument("image")
    p.add_argument("--name", default="")
    p = sub.add_parser("set"); p.add_argument("dir"); p.add_argument("page")
    p.add_argument("--corners"); p.add_argument("--auto", action="store_true")
    p.add_argument("--full", action="store_true")
    p.add_argument("--rotate", type=int)
    p.add_argument("--mode", choices=["auto", "colour", "color", "grey", "gray", "mono"])
    p.add_argument("--source", help="override the recorded corners_source label; undo uses this")
    p = sub.add_parser("order"); p.add_argument("dir"); p.add_argument("pages")
    p = sub.add_parser("remove"); p.add_argument("dir"); p.add_argument("page")
    p = sub.add_parser("restore"); p.add_argument("dir"); p.add_argument("page")
    p.add_argument("--at", type=int)
    p = sub.add_parser("ocr"); p.add_argument("dir"); p.add_argument("--page", default="")
    p.add_argument("--force", action="store_true")
    p = sub.add_parser("show"); p.add_argument("dir")
    p = sub.add_parser("finalise"); p.add_argument("dir"); p.add_argument("--out", required=True)
    p.add_argument("--ocr", action="store_true")
    p.add_argument("--no-text-layer", action="store_true")
    p = sub.add_parser("discard"); p.add_argument("dir")

    a = ap.parse_args()
    if getattr(a, "mode", None) in ("color", "gray"):
        a.mode = {"color": "colour", "gray": "grey"}[a.mode]

    fn = {"init": cmd_init, "add": cmd_add, "set": cmd_set, "order": cmd_order,
          "remove": cmd_remove, "restore": cmd_restore, "ocr": cmd_ocr,
          "show": cmd_show, "finalise": cmd_finalise, "discard": cmd_discard}[a.cmd]
    try:
        print(json.dumps(fn(a), indent=1))
    except SystemExit as e:
        # A command that bailed already formatted its own JSON.
        print(e.code if isinstance(e.code, str) else json.dumps({"ok": False, "error": str(e)}))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
