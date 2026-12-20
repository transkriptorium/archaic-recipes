# Regenerates the JPEG decode fixtures: `uv run --no-project --with pillow python gen.py` (Pillow 13.0.0).
# Synthetic images only. Each case writes <name>.jpg and what Pillow decodes it to:
# <name>.rgb (Image.open().convert("RGB")) and <name>.l (.convert("L")).
import io, random
from pathlib import Path
from PIL import Image

OUT = Path(__file__).parent
# name, size, mode, quality, subsampling (0=4:4:4, 1=4:2:2, 2=4:2:0), progressive
CASES = [
    ("s420_odd", (37, 29), "RGB", 75, 2, False),
    ("s420_even", (32, 16), "RGB", 90, 2, False),
    ("s420_q50", (64, 64), "RGB", 50, 2, False),
    ("s420_prog", (41, 27), "RGB", 80, 2, True),
    ("s422_odd", (40, 17), "RGB", 75, 1, False),
    ("s444_odd", (31, 23), "RGB", 85, 0, False),
    ("s444_q95", (24, 24), "RGB", 95, 0, False),
    ("grey_odd", (33, 21), "L", 80, 0, False),
]

def pic(w, h, mode, seed):
    r = random.Random(seed)
    im = Image.new("RGB", (w, h))
    px = im.load()
    for y in range(h):
        for x in range(w):
            # gradients, a hard colour edge, and noise: chroma upsampling and the IDCT both matter
            base = (x * 255 // max(w - 1, 1), y * 255 // max(h - 1, 1), (x * y) % 256)
            if (x // 7 + y // 5) % 3 == 0:
                base = (255 - base[0], base[2], 255 - base[1])
            px[x, y] = tuple(max(0, min(255, c + r.randrange(-12, 13))) for c in base)
    return im.convert(mode)

for i, (name, (w, h), mode, q, sub, prog) in enumerate(CASES):
    b = io.BytesIO()
    kw = dict(quality=q, progressive=prog)
    if mode == "RGB":
        kw["subsampling"] = sub
    pic(w, h, mode, i).save(b, "JPEG", **kw)
    (OUT / f"{name}.jpg").write_bytes(b.getvalue())
    d = Image.open(io.BytesIO(b.getvalue()))
    (OUT / f"{name}.rgb").write_bytes(d.convert("RGB").tobytes())
    d = Image.open(io.BytesIO(b.getvalue()))
    (OUT / f"{name}.l").write_bytes(d.convert("L").tobytes())
