#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["opencv-python-headless==5.0.0.93", "numpy==2.3.5", "pillow==13.0.0"]
# ///
"""OpenCV oracle for tables::cv of archaic-recipes-transforms (CPU only, run locally).

  uv run oracle/cvvec.py            # writes fixtures/bne/oracle/cv_vectors.json

Seeded inputs and OpenCV's outputs (sha256 plus the first 64 bytes) for adaptiveThreshold (Gaussian, THRESH_BINARY_INV),
morphologyEx OPEN/CLOSE, erode, dilate (rectangular all-ones kernels, odd and even), getRotationMatrix2D, warpAffine
(INTER_NEAREST, border 0), resize (INTER_AREA) and getGaussianKernel(CV_32F). The wheel's OpenCV version is recorded.
The target is OpenCV 5.0.0.93 (Python 3.12), the stack the production table pass runs on: its uint8 bilinear and nearest warps are
float kernels, so exact ties round to even where 4.x rounded them up; the "ties" vectors pin that.
"""
import hashlib, json, pathlib, struct
import cv2
import numpy as np
from PIL import Image

OUT = pathlib.Path(__file__).resolve().parent.parent / "fixtures/bne/oracle"
rng = np.random.default_rng(20261211)


def dig(a):
    b = np.ascontiguousarray(a).tobytes()
    return {"sha256": hashlib.sha256(b).hexdigest(), "head": list(b[:64])}


def hexs(a):
    return np.ascontiguousarray(a).tobytes().hex()


def bits(x):
    return struct.pack(">d", float(x)).hex()


def page(h, w, kind):
    """a grey plane that looks like print: dark strokes on a bright, slightly shaded ground, or pure noise"""
    if kind == "noise":
        return rng.integers(0, 256, (h, w), dtype=np.uint8)
    g = np.full((h, w), 235.0) + rng.normal(0, 3, (h, w))
    g += np.linspace(0, 25, w)[None, :]
    for _ in range(max(2, h * w // 900)):
        y, x = rng.integers(0, h), rng.integers(0, w)
        g[y:y + rng.integers(1, 6), x:x + rng.integers(1, 40)] = rng.integers(20, 120)
    for _ in range(3):  # a long rule each way
        g[rng.integers(0, h), :] = 60
        g[:, rng.integers(0, w)] = 70
    return np.clip(g, 0, 255).round().astype(np.uint8)


def binary(h, w, p):
    return (rng.random((h, w)) < p).astype(np.uint8)


def main():
    v = {"opencv": cv2.__version__}
    # adaptiveThreshold: widths around multiples of 8 hit the vector body and the scalar tails of both filter passes
    v["adaptive"] = []
    for h, w, block, c, kind in [
        (60, 203, 15, 12, "noise"), (41, 206, 15, 12, "print"), (50, 207, 17, 12, "noise"), (33, 211, 21, 5, "print"),
        (97, 64, 31, 12, "print"), (20, 40, 45, 12, "noise"), (7, 300, 15, 12, "print"), (300, 9, 15, 12, "noise"),
        (1, 50, 15, 12, "noise"), (50, 1, 15, 12, "noise"), (1, 1, 15, 12, "noise"), (12, 12, 15, 12.0, "print"),
        (80, 160, 27, 12, "print"), (80, 161, 13, 12, "noise"), (64, 129, 7, 12, "print"), (30, 90, 33, 3, "noise"),
        (120, 250, 61, 12, "print"), (45, 199, 11, 12, "noise"),
    ]:
        g = page(h, w, kind)
        v["adaptive"].append({"w": w, "h": h, "block": block, "c": c, "src": hexs(g),
                              "out": dig(cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, block, c))})
    # real cuts of a fixture page (decoded by Pillow): a table crop and a margin strip, with the block sizes and kernels the pass derives from
    # a median line height of 31 and 33 px, and the 0/1 ink they give
    pid = "agricultura_y_ganaderia__feeae2ed-7be4-47e1-b985-35f42f87cce4__p0016"
    page_im = Image.open(OUT.parent / f"pages/{pid}.jpg").convert("L")
    v["real"] = []
    for name, (x0, y0, x1, y1), mh in [("table", (366, 546, 366 + 746, 546 + 276), 31.0), ("margin", (0, 400, 200, 1000), 33.0)]:
        g = np.ascontiguousarray(np.asarray(page_im.crop((x0, y0, x1, y1))))
        h, w = g.shape
        block = max(15, int(1.5 * mh) | 1)
        ink = (cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, block, 12) > 0).astype(np.uint8)
        kernels = [(1, max(int(2.5 * mh), int(0.05 * h))), (max(3, int(0.06 * w)), 1), (3, 1), (1, 3), (3, 3), (7, 1), (1, 7)]
        morph = []
        for kw, kh in kernels:
            k = np.ones((kh, kw), np.uint8)
            morph.append({"kw": kw, "kh": kh, "open": dig(cv2.morphologyEx(ink, cv2.MORPH_OPEN, k)), "close": dig(cv2.morphologyEx(ink, cv2.MORPH_CLOSE, k)),
                          "dilate": dig(cv2.dilate(ink, k)), "erode": dig(cv2.erode(ink, k))})
        v["real"].append({"name": name, "w": w, "h": h, "block": block, "c": 12, "src": hexs(g), "adaptive": dig(cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, block, 12)), "morph": morph})
    # the float blur under adaptiveThreshold, bit for bit: every output of the vector body and of each scalar tail
    v["blur"] = []
    for h, w, n in [(24, 203, 15), (24, 206, 13), (24, 207, 17), (24, 211, 21), (24, 64, 31), (16, 200, 25), (16, 205, 29), (16, 215, 11),
                    (16, 198, 33), (14, 101, 45), (9, 17, 15)]:
        g = page(h, w, "noise").astype(np.float32)
        v["blur"].append({"w": w, "h": h, "n": n, "src": hexs(g), "out": dig(cv2.GaussianBlur(g, (n, n), 0, sigmaY=0, borderType=cv2.BORDER_REPLICATE | cv2.BORDER_ISOLATED))})
    # morphology on 0/1 ink-like planes and on 0..255 noise
    v["morph"] = []
    for h, w, p, kh, kw in [
        (40, 60, 0.5, 3, 3), (40, 60, 0.9, 1, 7), (40, 60, 0.9, 7, 1), (50, 70, 0.95, 11, 1), (50, 70, 0.95, 1, 23),
        (30, 30, 0.7, 4, 1), (30, 30, 0.7, 1, 6), (30, 30, 0.7, 2, 2), (30, 30, 0.5, 5, 5), (10, 12, 0.9, 40, 1),
        (10, 12, 0.9, 1, 40), (1, 20, 0.9, 1, 5), (20, 1, 0.9, 5, 1), (1, 1, 0.9, 3, 3), (64, 64, 0.97, 1, 15),
        (64, 64, 0.97, 21, 1), (35, 47, 0.6, 3, 1), (35, 47, 0.6, 1, 3), (35, 47, 0.6, 1, 5), (35, 47, 0.6, 7, 7),
    ]:
        for kind in ("bin", "noise"):
            src = binary(h, w, p) if kind == "bin" else rng.integers(0, 256, (h, w), dtype=np.uint8)
            k = np.ones((kh, kw), np.uint8)
            v["morph"].append({
                "w": w, "h": h, "kh": kh, "kw": kw, "src": hexs(src),
                "open": dig(cv2.morphologyEx(src, cv2.MORPH_OPEN, k)), "close": dig(cv2.morphologyEx(src, cv2.MORPH_CLOSE, k)),
                "dilate": dig(cv2.dilate(src, k)), "erode": dig(cv2.erode(src, k)),
            })
    # rotation matrices as the bits of the six doubles
    v["rotation"] = []
    for cx, cy, a in [(10.0, 20.0, 0.0), (373.0, 138.0, 0.7), (400.5, 99.5, -1.3), (0.0, 0.0, 2.0), (1.5, 2.5, -2.0),
                      (123.456, 78.9, 0.1), (500.0, 500.0, 1.9), (373.0, 138.0, -0.0), (31.0, 17.0, 45.0), (31.0, 17.0, 180.0)]:
        m = cv2.getRotationMatrix2D((cx, cy), a, 1.0)
        v["rotation"].append({"cx": cx, "cy": cy, "angle": a, "m": [bits(x) for x in m.ravel()]})
    # warpAffine nearest, uint8 and float32 planes (the slant search warps a float32 plane)
    v["warp"] = []
    for h, w, a, kind in [(60, 80, 0.7, "u8"), (60, 80, -1.9, "u8"), (101, 57, 2.0, "u8"), (33, 200, -0.3, "f32"),
                          (64, 64, 1.1, "f32"), (7, 9, 0.5, "u8"), (1, 30, 1.0, "u8"), (200, 3, -2.0, "u8"), (150, 150, 17.0, "u8"),
                          (80, 120, 0.0, "u8")]:
        src = binary(h, w, 0.4) if kind == "f32" else rng.integers(0, 256, (h, w), dtype=np.uint8)
        src = src.astype(np.float32) if kind == "f32" else src
        m = cv2.getRotationMatrix2D((w / 2, h / 2), a, 1.0)
        out = cv2.warpAffine(src, m, (w, h), flags=cv2.INTER_NEAREST)
        v["warp"].append({"w": w, "h": h, "angle": a, "kind": kind, "src": hexs(src), "m": [bits(x) for x in m.ravel()], "out": dig(out)})
    # resize INTER_AREA: uint8 ink (0/1) and noise, integer and fractional factors
    v["area"] = []
    for h, w, dw, dh, kind in [(300, 240, 192, 240, "bin"), (66, 400, 399, 65, "bin"), (150, 360, 240, 100, "bin"),
                               (97, 211, 50, 33, "noise"), (97, 211, 211, 40, "noise"), (64, 64, 32, 32, "noise"),
                               (100, 30, 9, 29, "bin"), (400, 140, 56, 160, "bin"), (50, 50, 1, 1, "noise"), (13, 17, 5, 7, "noise")]:
        src = binary(h, w, 0.3) if kind == "bin" else rng.integers(0, 256, (h, w), dtype=np.uint8)
        v["area"].append({"w": w, "h": h, "dw": dw, "dh": dh, "src": hexs(src), "out": dig(cv2.resize(src, (dw, dh), interpolation=cv2.INTER_AREA))})
    # remap INTER_LINEAR on float32: identity x map and a fractional y shift, then maps that move both
    v["remap"] = []
    for h, w, kind in [(40, 90, "y"), (33, 71, "y"), (25, 50, "xy"), (60, 20, "xy"), (1, 12, "xy"), (12, 1, "y")]:
        src = binary(h, w, 0.4).astype(np.float32)
        gx, gy = np.meshgrid(np.arange(w, dtype=np.float32), np.arange(h, dtype=np.float32))
        my = (gy + rng.uniform(-3, 3, (h, w))).astype(np.float32)
        mx = gx if kind == "y" else (gx + rng.uniform(-3, 3, (h, w))).astype(np.float32)
        v["remap"].append({"w": w, "h": h, "src": hexs(src), "mx": hexs(mx), "my": hexs(my),
                           "out": dig(cv2.remap(src, mx, my, interpolation=cv2.INTER_LINEAR))})
    # warpAffine INTER_LINEAR with BORDER_REPLICATE on a uint8 plane (the seam ink of the matrix fit), and remap INTER_LINEAR with
    # BORDER_REPLICATE on a 3-channel uint8 image (the dewarp resampling: integer x map, fractional y map; plus maps that move both)
    v["warp_lin"] = []
    for h, w, a in [(60, 80, 0.7), (60, 80, -1.9), (101, 57, 2.0), (7, 9, 0.5), (200, 3, -2.0), (150, 150, 17.0), (80, 120, 0.0), (120, 330, 0.3), (70, 260, -1.4)]:
        src = rng.integers(0, 256, (h, w), dtype=np.uint8)
        m = cv2.getRotationMatrix2D((w / 2, h / 2), a, 1.0)
        v["warp_lin"].append({"w": w, "h": h, "angle": a, "src": hexs(src), "m": [bits(x) for x in m.ravel()],
                              "out": dig(cv2.warpAffine(src, m, (w, h), flags=cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE))})
    v["remap_u8"] = []
    for h, w, kind in [(40, 90, "y"), (33, 71, "y"), (25, 50, "xy"), (60, 20, "xy"), (1, 12, "xy"), (12, 1, "y"), (90, 140, "y"), (50, 60, "far")]:
        src = rng.integers(0, 256, (h, w, 3), dtype=np.uint8)
        gx, gy = np.meshgrid(np.arange(w, dtype=np.float32), np.arange(h, dtype=np.float32))
        sc = 40.0 if kind == "far" else 3.0
        my = (gy + rng.uniform(-sc, sc, (h, w))).astype(np.float32)
        mx = gx if kind == "y" else (gx + rng.uniform(-sc, sc, (h, w))).astype(np.float32)
        v["remap_u8"].append({"w": w, "h": h, "src": hexs(src), "mx": hexs(mx), "my": hexs(my),
                              "out": dig(cv2.remap(src, mx, my, interpolation=cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE))})
    # exact ties: half-pixel and quarter-pixel positions on small uint8 planes (OpenCV 5.0 rounds the results and nearest coordinates to even)
    v["ties"] = []
    s4 = np.array([[0, 10, 20, 30], [40, 50, 60, 70], [80, 90, 100, 110], [120, 130, 140, 150]], np.uint8)
    s6 = np.array([[1, 2, 3, 4, 5, 6]], np.uint8).repeat(2, 0)
    for name, src, mxv in [("half", s6, [0.5, 1.5, 2.5, 3.5, 4.5]), ("quarter", s4, [0.25, 1.5, 2.75]), ("edge", s6, [-0.5, 4.5, 5.5, 6.5])]:
        mx = np.array([mxv], np.float32)
        my = np.zeros_like(mx)
        v["ties"].append({"kind": "remap", "name": name, "w": src.shape[1], "h": src.shape[0], "ow": mx.shape[1], "src": hexs(src),
                          "mx": hexs(mx), "my": hexs(my),
                          "out": dig(cv2.remap(src, mx, my, interpolation=cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE))})
    for t in (0.25, 0.3, 0.5, 0.75, -0.5, 1.5):
        m = np.array([[1, 0, t], [0, 1, t]], np.float64)
        for kind, fl, kw in [("warp_lin", cv2.INTER_LINEAR, {"borderMode": cv2.BORDER_REPLICATE}), ("warp_nn", cv2.INTER_NEAREST, {})]:
            v["ties"].append({"kind": kind, "name": f"shift{t}", "w": 4, "h": 4, "src": hexs(s4), "m": [bits(x) for x in m.ravel()],
                              "out": dig(cv2.warpAffine(s4, m, (4, 4), flags=fl, **kw))})
    # connectedComponentsWithStats (8-connectivity) bounding boxes in OpenCV's label order, incl. equal components on one block row
    v["cc"] = []
    def cc_case(img):
        n, _, st, _ = cv2.connectedComponentsWithStats(img, connectivity=8)
        v["cc"].append({"w": img.shape[1], "h": img.shape[0], "src": hexs(img), "boxes": [[int(x) for x in r[:4]] for r in st[1:]]})
    a = np.zeros((6, 12), np.uint8); a[0, 8:11] = 1; a[1, 1:4] = 1; cc_case(a)           # right one starts a row earlier, left one in the same block row
    a = np.zeros((6, 12), np.uint8); a[1, 1:4] = 1; a[0, 8:11] = 1; a[4, 2] = 1; a[3, 9] = 1; cc_case(a)
    a = np.zeros((8, 10), np.uint8); a[0:2, 0:2] = 1; a[0:2, 6:8] = 1; a[3, 3] = 1; a[2, 4] = 1; cc_case(a)
    for h, w, pr in [(40, 60, 0.15), (33, 47, 0.3), (1, 20, 0.5), (20, 1, 0.5)]:
        cc_case(binary(h, w, pr))
    v["gauss_kernel"] = [{"n": n, "k": [bits(x) for x in cv2.getGaussianKernel(n, 0, cv2.CV_64F).ravel()],
                          "kf": hexs(cv2.getGaussianKernel(n, 0, cv2.CV_32F))} for n in range(1, 70, 2)]
    (OUT / "cv_vectors.json").write_text(json.dumps(v))
    print("cv_vectors.json", cv2.__version__)


if __name__ == "__main__":
    main()
