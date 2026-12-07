#!/usr/bin/env python3
"""
orbit-scan.py — turn a photo of a document into a document.

    orbit-scan.py IN.jpg OUT.png [--mode auto|colour|grey|mono] [--ocr] [--pdf OUT.pdf]

Prints one JSON object describing what it did, so the daemon can report honestly rather than
claiming success for a photo it merely copied.

WHAT THIS IS FOR
----------------
The phone is the camera and nothing else (PROJECT_PLAN §6): its job is to take a picture and send
it. Cropping, perspective correction, contrast and OCR happen here, where there is CPU, memory and
a real toolchain — the phone has 2.5 GiB of RAM and an aggressive low-memory killer, so doing image
work there would be both slower and less reliable.

CORNER DETECTION, AND WHEN IT GIVES UP
--------------------------------------
Two paths, chosen by what is installed:

* **OpenCV** — Canny edges, contours, `approxPolyDP`. This is the reliable one.
* **numpy fallback** — gradient magnitude, threshold, then the extreme-point trick: on a mask of
  content, `x+y` is minimised at the top-left corner and maximised at the bottom-right, while
  `x-y` picks out the other two. It works when the page contrasts with the surface and fails on a
  white page on a white table.

**Either way, failing to find a page is reported, not hidden.** The output is still produced —
straightened if possible, merely enhanced if not — and `corners_found` says which happened. A
scanner that silently returns an uncropped photo teaches you not to trust it.
"""
import json
import os
import subprocess
import sys

import numpy as np
from PIL import Image, ImageFilter, ImageOps

try:
    import cv2
    # ORBIT_NO_CV2 forces the numpy path even when OpenCV is installed, so the fallback stays
    # exercised. Otherwise it would only ever run on machines without OpenCV, which is exactly
    # where nobody is watching it.
    HAVE_CV2 = not os.environ.get("ORBIT_NO_CV2")
except ImportError:
    HAVE_CV2 = False


def order_corners(pts: np.ndarray) -> np.ndarray:
    """Put four points in top-left, top-right, bottom-right, bottom-left order.

    Required because a perspective transform needs to know which corner is which, and contour
    finding returns them in whatever order it walked the outline.
    """
    pts = pts.reshape(4, 2).astype(np.float32)
    s, d = pts.sum(axis=1), np.diff(pts, axis=1).ravel()
    return np.array([
        pts[np.argmin(s)],   # top-left has the smallest x+y
        pts[np.argmin(d)],   # top-right has the smallest x-y
        pts[np.argmax(s)],   # bottom-right has the largest x+y
        pts[np.argmax(d)],   # bottom-left has the largest x-y
    ], dtype=np.float32)


def find_corners_cv2(img: Image.Image):
    a = np.array(img.convert("RGB"))
    h, w = a.shape[:2]
    # Work small: edge detection does not need full resolution and this keeps it fast on a phone
    # photo that may be 12 megapixels.
    scale = 900.0 / max(h, w)
    small = cv2.resize(a, (int(w * scale), int(h * scale))) if scale < 1 else a
    grey = cv2.cvtColor(small, cv2.COLOR_RGB2GRAY)
    grey = cv2.GaussianBlur(grey, (5, 5), 0)
    edges = cv2.Canny(grey, 60, 180)
    # Close small gaps so a page edge broken by a shadow is still one contour.
    edges = cv2.dilate(edges, np.ones((3, 3), np.uint8), iterations=1)
    cnts, _ = cv2.findContours(edges, cv2.RETR_LIST, cv2.CHAIN_APPROX_SIMPLE)
    cnts = sorted(cnts, key=cv2.contourArea, reverse=True)[:8]
    area_small = small.shape[0] * small.shape[1]
    for c in cnts:
        peri = cv2.arcLength(c, True)
        approx = cv2.approxPolyDP(c, 0.02 * peri, True)
        if len(approx) != 4:
            continue
        # A quadrilateral covering less than a fifth of the frame is furniture, not the document.
        if cv2.contourArea(approx) < 0.2 * area_small:
            continue
        if not cv2.isContourConvex(approx):
            continue
        inv = 1.0 / (scale if scale < 1 else 1.0)
        return order_corners(approx.astype(np.float32) * inv), "opencv"
    return None, "opencv"


def find_corners_numpy(img: Image.Image):
    grey = img.convert("L").filter(ImageFilter.GaussianBlur(2))
    a = np.asarray(grey, dtype=np.float32)
    gy, gx = np.gradient(a)
    mag = np.hypot(gx, gy)
    # A high percentile rather than a fixed threshold: exposure varies wildly between photos and
    # any absolute value would be wrong for half of them.
    thresh = np.percentile(mag, 96.0)
    ys, xs = np.nonzero(mag >= thresh)
    if len(xs) < 100:
        return None, "numpy"
    pts = np.stack([xs, ys], axis=1).astype(np.float32)
    # `d` must be y-x, not x-y, to match `order_corners`. With x-y the signs invert, top-right and
    # bottom-left swap, and the perspective transform then produces an image that is rotated 180
    # degrees and transposed — a portrait page comes out landscape and the text reads backwards.
    # Caught by OCR on a synthetic page: "ORBIT SCANNER" came back as "OwBLL 2CYNMEK".
    s, d = pts.sum(axis=1), pts[:, 1] - pts[:, 0]
    corners = np.array([
        pts[np.argmin(s)],   # top-left:     smallest x+y
        pts[np.argmin(d)],   # top-right:    smallest y-x
        pts[np.argmax(s)],   # bottom-right: largest x+y
        pts[np.argmax(d)],   # bottom-left:  largest y-x
    ], dtype=np.float32)
    # Shoelace area of the quadrilateral. Written out rather than using np.cross, which deprecated
    # 2-vector input in NumPy 2.0.
    x, y = corners[:, 0], corners[:, 1]
    area = 0.5 * abs(np.dot(x, np.roll(y, -1)) - np.dot(y, np.roll(x, -1)))
    if area < 0.2 * a.shape[0] * a.shape[1]:
        return None, "numpy"
    return corners, "numpy"


def plausible_page(corners, size) -> tuple:
    """Is this quadrilateral believable as the page in a photo? Returns (ok, reason).

    Detection does not fail by returning nothing — it fails by returning a confident, tidy
    quadrilateral around the wrong thing, and a wrong crop is worse than no crop: the output looks like
    a deliberate scan of a fragment, so it is not obviously broken, and the discarded part of the
    document is gone.

    The test that matters is **whether any corner sits on the frame edge**. If it does, the boundary the
    detector locked onto continues outside the photo, so what it found is the edge of the *image*, not
    the edge of the page — and cropping to it throws away whatever was off-frame.

    Measured on seven real captures, three of which produced unreadable fragments:

        bad crops   1-3 corners on the frame edge, closest corner 0.00-0.27% of the short side
        good crops  0 corners on the frame edge,   closest corner 2.07-8.59%

    Separation is complete, so the threshold sits in the gap with margin either side. Two earlier
    candidates were tried and discarded on the same data: the fraction of the frame covered overlapped
    entirely (57-78% for both good and bad), and aspect ratio only worked because every good sample
    happened to be A4 — it would have rejected letter, legal and receipts.
    """
    w, h = size
    quad = np.asarray(corners, dtype=np.float64).reshape(4, 2)
    short = float(min(w, h))

    # A corner this close to the border is on it. 1% of the short side: comfortably above the 0.27%
    # seen on a genuinely clipped page and comfortably below the 2.07% of the tightest good one.
    ON_EDGE = 0.01
    on_edge = sum(
        1 for px, py in quad
        if min(px, w - px, py, h - py) / short < ON_EDGE
    )
    if on_edge:
        return False, (
            f"{on_edge} of 4 corners sit on the edge of the photo, so the page continues outside "
            "the frame"
        )

    # Degenerate shapes cannot be warped meaningfully, whatever else is true of them.
    sides = [float(np.linalg.norm(quad[(i + 1) % 4] - quad[i])) for i in range(4)]
    if min(sides) <= 1.0:
        return False, "the detected page has a zero-length side"

    # Convexity. A self-intersecting or dented quad warps into a mess. This is a statement about what
    # a flat rectangle photographed through a lens can look like, not a tuned threshold.
    def cross(o, a, b):
        return (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    signs = [cross(quad[i], quad[(i + 1) % 4], quad[(i + 2) % 4]) for i in range(4)]
    if not (all(v > 0 for v in signs) or all(v < 0 for v in signs)):
        return False, "the detected corners do not form a convex shape"

    return True, ""


def warp(img: Image.Image, corners: np.ndarray) -> Image.Image:
    """Perspective-correct to a rectangle sized by the document's own edges."""
    tl, tr, br, bl = corners
    wide = int(max(np.linalg.norm(br - bl), np.linalg.norm(tr - tl)))
    tall = int(max(np.linalg.norm(tr - br), np.linalg.norm(tl - bl)))
    wide, tall = max(wide, 50), max(tall, 50)

    if HAVE_CV2:
        m = cv2.getPerspectiveTransform(
            corners, np.array([[0, 0], [wide, 0], [wide, tall], [0, tall]], dtype=np.float32)
        )
        return Image.fromarray(cv2.warpPerspective(np.array(img.convert("RGB")), m, (wide, tall)))

    # Pillow wants the transform the other way round: destination -> source.
    src = [(0, 0), (wide, 0), (wide, tall), (0, tall)]
    dst = [tuple(p) for p in corners]
    a = []
    for (x, y), (u, v) in zip(src, dst):
        a.append([x, y, 1, 0, 0, 0, -u * x, -u * y])
        a.append([0, 0, 0, x, y, 1, -v * x, -v * y])
    coeffs = np.linalg.solve(np.array(a, dtype=np.float64),
                             np.array([c for p in dst for c in p], dtype=np.float64))
    return img.convert("RGB").transform((wide, tall), Image.PERSPECTIVE, coeffs.tolist(),
                                        Image.BICUBIC)


def white_balance(img: Image.Image) -> Image.Image:
    """Make the paper white, whatever light it was photographed under.

    A page shot under a warm bulb or a green-tinted LED comes out warm or green, and a scan that
    reproduces the room's lighting looks wrong in a way people read as "bad scan" — a real scanner
    supplies its own light, so paper is always white. `ImageOps.autocontrast` is not enough on its
    own: it stretches each channel to the same output range, which fixes a mild cast but leaves a
    strong one visible, as a green page in a test document showed.

    The paper is taken to be the 95th percentile of each channel rather than the maximum, so one
    specular highlight or a white speck cannot set the whole balance, and each channel is scaled so
    that point lands near white. Where a channel has almost no signal the scale is left alone rather
    than amplified, since multiplying up an empty channel only amplifies noise.
    """
    a = np.asarray(img.convert("RGB"), dtype=np.float32)
    out = a.copy()
    for c in range(3):
        p95 = float(np.percentile(a[:, :, c], 95))
        if p95 < 20.0:
            continue
        out[:, :, c] = a[:, :, c] * (245.0 / p95)
    return Image.fromarray(np.clip(out, 0, 255).astype(np.uint8), mode="RGB")


def enhance(img: Image.Image, mode: str) -> Image.Image:
    if mode == "colour":
        return ImageOps.autocontrast(white_balance(img), cutoff=1)
    grey = ImageOps.autocontrast(img.convert("L"), cutoff=1)
    if mode == "grey":
        return grey
    # mono: local thresholding, so a shadow across the page does not black out half of it. A single
    # global threshold is what makes naive scans unreadable on one side.
    a = np.asarray(grey, dtype=np.float32)
    blur = np.asarray(grey.filter(ImageFilter.GaussianBlur(25)), dtype=np.float32)
    out = np.where(a > blur - 10, 255, 0).astype(np.uint8)
    return Image.fromarray(out, mode="L")


def main() -> int:
    if len(sys.argv) < 3:
        print(json.dumps({"ok": False, "error": "usage: orbit-scan.py IN OUT [--mode m] [--ocr] [--pdf F]"}))
        return 2
    src, dst = sys.argv[1], sys.argv[2]
    args = sys.argv[3:]
    mode = args[args.index("--mode") + 1] if "--mode" in args else "auto"
    want_ocr = "--ocr" in args
    pdf = args[args.index("--pdf") + 1] if "--pdf" in args else None

    try:
        img = Image.open(src)
        # Phone photos carry an orientation tag; ignoring it produces a sideways scan.
        img = ImageOps.exif_transpose(img)
    except Exception as e:
        print(json.dumps({"ok": False, "error": f"cannot read {src}: {e}"}))
        return 1

    corners, detector = (find_corners_cv2(img) if HAVE_CV2 else find_corners_numpy(img))
    if corners is None and HAVE_CV2:
        # Fall back rather than give up: the numpy method succeeds on some images Canny misses,
        # notably very low-contrast ones.
        corners, detector = find_corners_numpy(img)

    # A detection that does not look like a page is discarded rather than applied. See
    # `plausible_page`: the damaging failure is a confident crop around the wrong thing.
    rejected = None
    if corners is not None:
        ok, why = plausible_page(corners, img.size)
        if not ok:
            rejected = why
            corners = None

    straightened = corners is not None
    out = warp(img, corners) if straightened else img
    if mode == "auto":
        # Grey by default: a photographed document is nearly always text, and mono can destroy
        # faint pen or a stamp. Colour is the deliberate choice, not the automatic one.
        mode = "grey"
    out = enhance(out, mode)
    out.save(dst)

    result = {
        "ok": True,
        "output": dst,
        "size": list(out.size),
        "corners_found": straightened,
        "detector": detector,
        "mode": mode,
        # Stated plainly. A scanner that silently returns an uncropped photo teaches you not to
        # trust it, so the one case that matters is called out.
        # Stated plainly, and distinguishing the two reasons: nothing was found at all, versus
        # something was found and deliberately not trusted. They call for different actions from the
        # user — better contrast in the first case, a photo taken further back in the second.
        "note": None if straightened else (
            f"a page outline was found but not used: {rejected}. The image was enhanced but NOT "
            "cropped. Most often the page edges are outside the frame — photograph the whole page, "
            "or set the corners by hand."
            if rejected else
            "no page outline was found, so the image was enhanced but NOT cropped or straightened — "
            "usually a page that does not contrast with the surface under it"
        ),
        "corners_rejected": rejected,
    }

    # The DPI the PDF page geometry is written at.
    #
    # This is a declaration, not a measurement — the scan is a crop of a photo, so its true physical
    # size is unknowable. A fixed DPI therefore produces an arbitrary page: at 200 DPI this test
    # scan came out 4.6x6.3in, while a 12 MP phone photo of the same page would come out over 12in
    # wide. Same document, wildly different pages.
    #
    # So the DPI is derived instead, to put the long edge at A4 height. Anything a phone camera is
    # pointed at is overwhelmingly a page, and a page that prints and previews as A4 is right far
    # more often than one sized by whatever the sensor happened to be.
    A4_LONG_IN = 11.69
    try:
        _w, _h = Image.open(dst).size
        PDF_DPI = max(_w, _h) / A4_LONG_IN
    except Exception:
        PDF_DPI = 200.0

    if want_ocr:
        # Tesseract wants ~300 DPI and degrades sharply below ~150.
        #
        # A scan saved at the page's own pixel size lands around 120 DPI when the source photo is
        # modest, and that is exactly the band where OCR becomes a coin flip: two near-identical
        # scans of the same page, both estimated at 122-123 DPI, produced clean text from one and
        # "i z 3" from the other. A real 12 MP phone photo gives a far bigger page and would be
        # fine, but relying on the input being large is not a design.
        #
        # So OCR runs on an upscaled copy. Upscaling adds no detail, but it gives tesseract's
        # layout analysis the pixel scale it expects, which is what was actually missing.
        ocr_src = dst
        try:
            im = Image.open(dst)
            short = min(im.size)
            if short < 1700:
                factor = min(3.0, 1700.0 / short)
                big = im.resize((int(im.width * factor), int(im.height * factor)), Image.LANCZOS)
                ocr_src = dst + ".ocr.png"
                big.save(ocr_src, dpi=(300, 300))
                result["ocr_upscaled"] = round(factor, 2)
        except Exception:
            ocr_src = dst
        # When a PDF is also wanted, tesseract writes it in the same pass. This matters: the
        # previous version built the PDF from the image with PIL and OCR'd separately, so the text
        # was recognised and then thrown away — the PDF had no text layer and `pdftotext` on it
        # returned nothing. A scanned document you cannot search is half a scanner.
        #
        # Tesseract sizes the PDF page as pixels / DPI, and the image handed to it here has been
        # upscaled by `factor`, so the DPI passed must be scaled by the same factor or the page
        # comes out physically smaller than intended.
        pdf_via_ocr = False
        try:
            outs = ["stdout"]
            r = subprocess.run(["tesseract", ocr_src, "stdout", "--dpi", "300"],
                               capture_output=True, text=True, timeout=120)
            text = r.stdout.strip()
            result["text"] = text
            result["words"] = len(text.split())
            if pdf:
                factor = result.get("ocr_upscaled", 1.0) or 1.0
                base = pdf[:-4] if pdf.lower().endswith(".pdf") else pdf
                rp = subprocess.run(
                    ["tesseract", ocr_src, base, "--dpi", str(int(round(PDF_DPI * factor))), "pdf"],
                    capture_output=True, text=True, timeout=180)
                if rp.returncode == 0 and os.path.exists(base + ".pdf"):
                    result["pdf"] = base + ".pdf"
                    result["pdf_searchable"] = True
                    pdf_via_ocr = True
                else:
                    result["pdf_error"] = (rp.stderr or "tesseract pdf failed").strip()[:200]
        except FileNotFoundError:
            result["ocr_error"] = "tesseract is not installed"
        except Exception as e:
            result["ocr_error"] = str(e)
        finally:
            if ocr_src != dst:
                try:
                    import os as _os
                    _os.remove(ocr_src)
                except OSError:
                    pass

    if pdf and not result.get("pdf_searchable"):
        # Either OCR was not asked for, or tesseract could not write the PDF. An image-only PDF is
        # still worth having; it is just not searchable, and says so.
        try:
            Image.open(dst).convert("RGB").save(pdf, "PDF", resolution=PDF_DPI)
            result["pdf"] = pdf
            result["pdf_searchable"] = False
        except Exception as e:
            result["pdf_error"] = str(e)

    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
