#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==11.1.0", "numpy==2.4.4"]
# ///
"""Pillow oracle for the pil module of archaic-recipes-transforms (CPU only, run locally).

  uv run oracle/pilvec.py            # writes fixtures/bne/oracle/decode.json and pil_vectors.json

decode.json: per fixture page the decoded RGB sha256 and a 16x16 thumbnail (the testkit's thumbnail rule) and
a 64x64 centre sample.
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


def decode():
    pages = {}
    for p in sorted((ROOT / "pages").glob("*.jpg")):
        im = Image.open(p).convert("RGB")
        pages[p.stem] = {"w": im.width, "h": im.height, "rgb_sha256": hashlib.sha256(im.tobytes()).hexdigest(), "thumb": thumb(im),
                    "sample": list(im.crop((im.width // 2 - 32, im.height // 2 - 32, im.width // 2 + 32, im.height // 2 + 32)).tobytes())}
    (OUT / "decode.json").write_text(json.dumps(pages, indent=1))


def rimg(rng, w, h):
    return Image.frombytes("RGB", (w, h), bytes(rng.randrange(256) for _ in range(w * h * 3)))


def vectors():
    rng = random.Random(20261211)
    v = {"crop": [], "polygon": [], "composite": [], "percentile": [], "gray": [], "rectangle": [], "resize": []}
    for w, h in [(13, 9), (40, 31)]:
        im = rimg(rng, w, h)
        for box in [(2, 1, w - 1, h - 2), (-5, -3, w // 2, h // 2), (w - 4, h - 4, w + 6, h + 5)]:
            v["crop"].append({"w": w, "h": h, "rgb": list(im.tobytes()), "box": box, "out": dig(im.crop(box).tobytes())})
        v["gray"].append({"w": w, "h": h, "rgb": list(im.tobytes()), "out": dig(im.convert("L").tobytes())})
        a = im
        b = rimg(rng, w, h)
        m = Image.frombytes("L", (w, h), bytes(rng.randrange(256) for _ in range(w * h)))
        v["composite"].append({"w": w, "h": h, "a": list(a.tobytes()), "b": list(b.tobytes()), "mask": list(m.tobytes()), "out": dig(Image.composite(a, b, m).tobytes())})
        for q in (90, 50, 7.5):
            arr = np.asarray(im).reshape(-1, 3)
            v["percentile"].append({"w": w, "h": h, "rgb": list(im.tobytes()), "q": q, "out": [int(x) for x in np.percentile(arr, q, axis=0)]})
    for width in range(1, 6):
        w, h = 30, 22
        base = rimg(rng, w, h)
        pre = list(base.tobytes())
        bx = (3, 2, w - 3, h - 2)
        ImageDraw.Draw(base).rectangle(bx, outline=(250, 10, 30), width=width)
        v["rectangle"].append({"w": w, "h": h, "rgb": pre, "box": bx, "width": width, "color": [250, 10, 30], "out": dig(base.tobytes())})
    polys = {
        "concave": [(2, 2), (28, 3), (27, 20), (15, 8), (3, 21)],
        "touching": [(2, 2), (20, 2), (11, 12), (20, 22), (2, 22), (11, 12)],
        "subpixel": [(2.3, 2.7), (25.6, 4.1), (22.9, 19.5), (5.5, 17.25)],
        "thin": [(3, 3), (4, 3), (4, 25), (3, 25)],
        "triangle": [(1.5, 20.5), (14.5, 1.5), (28.5, 20.5)],
        "star": [(15, 1), (18, 11), (28, 11), (20, 17), (23, 27), (15, 21), (7, 27), (10, 17), (2, 11), (12, 11)],
    }
    for n in range(80):  # random polygons, sub-pixel vertices, some outside the canvas
        polys[f"random{n}"] = [(rng.uniform(-4, 34), rng.uniform(-4, 32)) for _ in range(rng.randint(3, 9))]
    for name, pts in polys.items():
        m = Image.new("L", (30, 28), 0)
        ImageDraw.Draw(m).polygon(pts, fill=255)
        v["polygon"].append({"name": name, "w": 30, "h": 28, "pts": pts, "out": dig(m.tobytes())})
    for (w, h) in [(17, 11), (40, 25)]:
        im = rimg(rng, w, h)
        for (nw, nh) in [(w * 2, h * 2), (w + 5, h * 3), (w // 2, h // 2), (7, 5), (w * 3 // 2 + 1, h // 3 + 1), (w, h * 2)]:
            for name, f in (("bicubic", Image.BICUBIC), ("lanczos", Image.LANCZOS)):
                v["resize"].append({"filter": name, "w": w, "h": h, "rgb": list(im.tobytes()), "nw": nw, "nh": nh, "out": dig(im.resize((nw, nh), f).tobytes())})
    (OUT / "pil_vectors.json").write_text(json.dumps(v))


if __name__ == "__main__":
    decode()
    vectors()
