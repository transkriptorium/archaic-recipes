#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.3.0", "numpy==2.4.4"]
# ///
"""Pillow oracle for the pil module of archaic-recipes-transforms (CPU only, run locally).

  uv run oracle/pilvec.py            # writes fixtures/bne/oracle/decode.json and pil_vectors.json

decode.json: per fixture page the decoded RGB sha256 and a 16x16 thumbnail (the testkit's thumbnail rule) and
three 64x64 samples (corner, centre, right edge) as hex.
pil_vectors.json: seeded inputs and Pillow's outputs (sha256 plus the first 64 bytes) for crop, polygon,
composite, percentile, convert('L'), rectangle and resize.
"""
import hashlib, json, pathlib, random
import numpy as np
from PIL import Image, ImageDraw

ROOT = pathlib.Path(__file__).resolve().parent.parent / "fixtures/bne"
OUT = ROOT / "oracle"


def dig(b):
    return {"sha256": hashlib.sha256(b).hexdigest(), "head": list(b[:64])}


def thumb(im):
    w, h = im.size
    g = np.asarray(im.convert("L"), dtype=np.uint64)
    out = []
    for j in range(16):
        y0, y1 = j * h // 16, max((j + 1) * h // 16, j * h // 16 + 1)
        for i in range(16):
            x0, x1 = i * w // 16, max((i + 1) * w // 16, i * w // 16 + 1)
            n = (x1 - x0) * (y1 - y0)
            out.append(int((2 * int(g[y0:y1, x0:x1].sum()) + n) // (2 * n)))
    return out


REGIONS = ("corner", "centre", "edge")


def regions(im):
    """Three 64x64 boxes: top-left corner, centre, middle of the right edge."""
    w, h = im.size
    return [(0, 0), (w // 2 - 32, h // 2 - 32), (w - 64, h // 2 - 32)]


def decode():
    pages = {}
    for p in sorted((ROOT / "pages").glob("*.jpg")):
        im = Image.open(p).convert("RGB")
        pages[p.stem] = {
            "w": im.width,
            "h": im.height,
            "thumb": thumb(im),
            "samples": [im.crop((x, y, x + 64, y + 64)).tobytes().hex() for x, y in regions(im)],
        }
    (OUT / "decode.json").write_text(json.dumps(pages, separators=(",", ":")))


def rimg(rng, w, h):
    return Image.frombytes("RGB", (w, h), bytes(rng.randrange(256) for _ in range(w * h * 3)))


def hx(im):
    return im.tobytes().hex()


def tryit(fn):
    """Pillow's result digest and size, or None when Pillow raises (the Rust side must refuse too)."""
    try:
        r = fn()
    except (ValueError, TypeError, IndexError):
        return None
    return {"size": list(r.size), **dig(r.tobytes())}


def vectors():
    rng = random.Random(20261211)
    v = {"crop": [], "polygon": [], "composite": [], "percentile": [], "gray": [], "rectangle": [], "resize": []}
    for w, h in [(13, 9), (40, 31)]:
        im = rimg(rng, w, h)
        boxes = [
            (2, 1, w - 1, h - 2), (-5, -3, w // 2, h // 2), (w - 4, h - 4, w + 6, h + 5),
            (-20, -20, -5, -5), (w + 3, h + 3, w + 9, h + 9),  # fully outside
            (4, 4, 4, 9), (4, 4, 9, 4), (4, 4, 4, 4), (-3, -3, -3, -3),  # zero-sized
            (9, 2, 3, 8), (2, 8, 8, 3), (9, 9, 3, 3),  # reversed: Pillow raises
            (-4, 2, 5, 6), (2, -4, 6, 5), (3, 2, w + 5, 6), (3, 2, 7, h + 5),  # overhang one edge
        ]
        for box in boxes:
            v["crop"].append({"w": w, "h": h, "rgb": hx(im), "box": box, "out": tryit(lambda: im.crop(box))})
        v["gray"].append({"w": w, "h": h, "rgb": hx(im), "out": dig(im.convert("L").tobytes())})
        b = rimg(rng, w, h)
        m = Image.frombytes("L", (w, h), bytes(rng.randrange(256) for _ in range(w * h)))
        v["composite"].append({"w": w, "h": h, "a": hx(im), "b": hx(b), "mask": m.tobytes().hex(), "out": dig(Image.composite(im, b, m).tobytes())})
        for q in (0, 100, 90, 50, 7.5, 33.3):
            arr = np.asarray(im).reshape(-1, 3)
            v["percentile"].append({"w": w, "h": h, "rgb": hx(im), "q": q, "out": [int(x) for x in np.percentile(arr, q, axis=0)]})
    # uniform image, a single pixel, and an empty one (numpy raises; Rust returns None)
    for w, h in [(6, 5), (1, 1)]:
        im = Image.new("RGB", (w, h), (17, 99, 250))
        for q in (0, 50, 100):
            arr = np.asarray(im).reshape(-1, 3)
            v["percentile"].append({"w": w, "h": h, "rgb": hx(im), "q": q, "out": [int(x) for x in np.percentile(arr, q, axis=0)]})
    v["percentile"].append({"w": 0, "h": 0, "rgb": "", "q": 90, "out": None})
    W, H = 30, 22
    boxes = [
        (3, 2, W - 3, H - 2), (-5, 3, 12, 15), (18, 3, W + 6, 15), (4, -4, 20, 9), (4, 10, 20, H + 7),  # overhang each edge
        (-4, -4, W + 4, H + 4), (-30, -30, -10, -10), (W + 5, H + 5, W + 20, H + 20),  # surrounding, fully off-image
        (5, 5, 5, 12), (5, 5, 14, 5), (5, 5, 5, 5), (5, 5, 7, 12), (5, 5, 14, 7), (5, 5, 8, 8), (5, 5, 6, 6),  # zero or thin
        (0, 0, W - 1, H - 1), (0, 0, W, H),
    ]
    for width in range(1, 6):
        for bx in boxes:
            base = rimg(rng, W, H)
            pre = hx(base)
            ImageDraw.Draw(base).rectangle(bx, outline=(250, 10, 30), width=width)
            v["rectangle"].append({"w": W, "h": H, "rgb": pre, "box": bx, "width": width, "color": [250, 10, 30], "out": dig(base.tobytes())})
    polys = {
        "concave": [(2, 2), (28, 3), (27, 20), (15, 8), (3, 21)],
        "touching": [(2, 2), (20, 2), (11, 12), (20, 22), (2, 22), (11, 12)],
        "subpixel": [(2.3, 2.7), (25.6, 4.1), (22.9, 19.5), (5.5, 17.25)],
        "thin": [(3, 3), (4, 3), (4, 25), (3, 25)],
        "triangle": [(1.5, 20.5), (14.5, 1.5), (28.5, 20.5)],
        "star": [(15, 1), (18, 11), (28, 11), (20, 17), (23, 27), (15, 21), (7, 27), (10, 17), (2, 11), (12, 11)],
        "two_points": [(3, 3), (20, 15)],
        "two_points_same_row": [(3, 6), (20, 6)],
        "two_points_vertical": [(6, 2), (6, 20)],
        "collinear": [(2, 2), (10, 10), (20, 20)],
        "collinear_h": [(2, 5), (10, 5), (25, 5)],
        "collinear_v": [(5, 2), (5, 10), (5, 25)],
        "repeated": [(4, 4), (4, 4), (4, 4)],
        "bowtie": [(2, 2), (25, 20), (25, 2), (2, 20)],
        "bowtie2": [(2, 2), (20, 18), (20, 2), (2, 18), (2, 2)],
        "pentagram": [(14, 1), (22, 24), (3, 9), (25, 9), (6, 24)],
        "rect_on_pixels": [(3, 3), (20, 3), (20, 15), (3, 15)],
        "rect_closed": [(3, 3), (20, 3), (20, 15), (3, 15), (3, 3)],
        "diamond": [(14, 2), (24, 12), (14, 22), (4, 12)],
        "tiny_subpixel": [(3.2, 3.2), (3.8, 3.2), (3.5, 3.9)],
        "tiny_pixel": [(3, 3), (4, 3), (4, 4), (3, 4)],
        "one_pixel": [(3, 3), (3, 3), (3, 4)],
        "stairs": [(2, 2), (8, 2), (8, 6), (14, 6), (14, 10), (20, 10), (20, 14), (2, 14)],
        "corner_touch": [(2, 2), (10, 10), (18, 2), (18, 18), (2, 18)],
        "outside": [(-10, -10), (-3, -10), (-3, 40), (-10, 40)],
        "covering": [(-5, -5), (50, -5), (50, 50), (-5, 50)],
    }
    for n in range(120):  # random polygons, sub-pixel vertices, some outside the canvas
        polys[f"random{n}"] = [(rng.uniform(-4, 34), rng.uniform(-4, 32)) for _ in range(rng.randint(3, 9))]
    for cw, ch in [(30, 28), (7, 5), (64, 40)]:
        for name, pts in polys.items():
            pts = [(x * cw / 30, y * ch / 28) for x, y in pts] if name.startswith("random") else pts
            m = Image.new("L", (cw, ch), 0)
            ImageDraw.Draw(m).polygon(pts, fill=255)
            v["polygon"].append({"name": f"{name}@{cw}x{ch}", "w": cw, "h": ch, "pts": pts, "out": dig(m.tobytes())})
    cases = [  # (source size, output sizes)
        ((17, 11), [(34, 22), (22, 33), (8, 5), (7, 5), (26, 4), (17, 22), (1, 1), (1, 9), (13, 1), (51, 33)]),
        ((40, 25), [(80, 50), (20, 12), (7, 5), (61, 9), (40, 50), (1, 25), (40, 1), (1, 1), (3, 3)]),
        ((13, 7), [(26, 14), (5, 3), (39, 21), (13, 1), (1, 7), (20, 5), (100, 70)]),
        ((400, 20), [(17, 20), (17, 3), (20, 1), (400, 7), (21, 21)]),
        ((1000, 3), [(7, 3), (7, 1), (50, 2), (1, 1)]),
        ((3, 1000), [(3, 7), (2, 50), (1, 1)]),
        ((1, 9), [(1, 3), (4, 9), (5, 20), (1, 1)]),
        ((9, 1), [(3, 1), (9, 4), (20, 5)]),
    ]
    for (w, h), outs in cases:
        im = rimg(rng, w, h)
        for nw, nh in outs:
            for name, f in (("bicubic", Image.BICUBIC), ("lanczos", Image.LANCZOS)):
                v["resize"].append({"filter": name, "w": w, "h": h, "rgb": hx(im), "nw": nw, "nh": nh, "out": tryit(lambda: im.resize((nw, nh), f))})
    # Pillow refuses a zero-sized target
    im = rimg(rng, 6, 4)
    for nw, nh in [(0, 3), (3, 0)]:
        for name in ("bicubic", "lanczos"):
            v["resize"].append({"filter": name, "w": 6, "h": 4, "rgb": hx(im), "nw": nw, "nh": nh, "out": None})
    (OUT / "pil_vectors.json").write_text(json.dumps(v, separators=(",", ":")))


if __name__ == "__main__":
    decode()
    vectors()
