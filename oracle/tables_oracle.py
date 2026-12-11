#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["opencv-python-headless==4.13.0.92", "numpy==2.4.4", "pillow==12.3.0", "lxml"]
# ///
"""Python oracle for the grid stage of the table pass (tables::{prep,geom} of archaic-recipes-transforms). CPU only, local.

  uv run oracle/tables_oracle.py       # writes fixtures/bne/oracle/<pid>.tables.grid.json for the 12 fixture pages

It runs the Python functions on the fixture pages: the table blocks of the input ALTO (the recorded abbr output), the gathered lines,
the tightened word boxes (`_text_ink`, `_ink_box` taken from table_pass.py by name, the rest of that script needs vllm), the Qwen
column count from the recorded answer, and `table_matrix`'s geometry (`_slant`, `_slant_words`, `_lattice`, `_lattice_cells`,
`_row_points`, `_line_points`, `curvature`, `_pitch`, `drift_field`, `chain_field`) on every table crop. The grey crop is stored
(PNG) so the Rust test starts from the very bytes the Python saw: only the JPEG decoder differs between the two stacks.
It also checks, per page, that the tightened boxes reproduce the String boxes of the recorded `tables.after_pass.alto.xml`.
"""
import ast, base64, hashlib, io, json, math, os, pathlib, sys
import cv2
import numpy as np
from lxml import etree as ET
from PIL import Image

ROOT = pathlib.Path(__file__).resolve().parent.parent
FX = ROOT / "fixtures/bne"
sys.path.insert(0, str(ROOT / "services/passes/bne"))
import table_matrix as TM  # noqa: E402

T_MIN_LINES = 20
SRC = (ROOT / "services/passes/bne/table_pass.py").read_text()


def lift(*names):
    """the named top-level definitions of table_pass.py, executed alone"""
    tree = ast.parse(SRC)
    keep = [n for n in tree.body
            if (isinstance(n, ast.FunctionDef) and n.name in names)
            or (isinstance(n, ast.Assign) and any(isinstance(t, ast.Name) and t.id in names for t in n.targets))]
    ns = {}
    exec(compile(ast.Module(body=keep, type_ignores=[]), "table_pass.py", "exec"), ns)
    return ns


NS = lift("_text_ink", "_ink_box", "QPROMPT", "QRE")
qn = lambda e: e.tag.split("}")[-1]


def dig(a):
    b = np.ascontiguousarray(a).tobytes()
    return {"shape": list(np.shape(a)), "sha256": hashlib.sha256(b).hexdigest()}


def png(gray):
    b = io.BytesIO()
    Image.fromarray(gray).save(b, "PNG", optimize=True)
    return base64.b64encode(b.getvalue()).decode()


def clean(x):
    """json-ready: numpy scalars and arrays to python, tuples to lists"""
    if isinstance(x, dict):
        return {k: clean(v) for k, v in x.items()}
    if isinstance(x, (list, tuple)):
        return [clean(v) for v in x]
    if isinstance(x, np.ndarray):
        return clean(x.tolist())
    if isinstance(x, (np.floating, np.integer)):
        return x.item()
    return x


def gather(root, b, x, y, w, h, ns):
    """table_pass.py lines 267-278: own lines, then the lines of other blocks inside the frame"""
    L = []
    own = b.findall(ns + "TextLine")
    foreign = [tl for ob in root.iter(ns + "TextBlock") if ob is not b and not (ob.get("ID") or "").startswith("closing_block")
               and (ob.get("TYPE") or "") not in ("table", "table_cell", "neighbour_page", "stamp")
               for tl in ob.findall(ns + "TextLine")
               if x <= float(tl.get("HPOS")) + float(tl.get("WIDTH")) / 2 <= x + w and y <= float(tl.get("VPOS")) + float(tl.get("HEIGHT")) / 2 <= y + h]
    for tl in own + foreign:
        lx, ly, lw, lh = (float(tl.get(a)) for a in ("HPOS", "VPOS", "WIDTH", "HEIGHT")); bl = (tl.get("BASELINE") or "").strip()
        base = ([[float(p.split(",")[0]) - x, float(p.split(",")[1]) - y] for p in bl.split()] if "," in bl else
                [[lx - x, (float(bl) if bl else ly + lh) - y], [lx + lw - x, (float(bl) if bl else ly + lh) - y]])
        ws = [dict(el=s_, line=tl, idx=ix_, box=[float(s_.get("HPOS")) - x, float(s_.get("VPOS")) - y, float(s_.get("HPOS")) + float(s_.get("WIDTH")) - x, float(s_.get("VPOS")) + float(s_.get("HEIGHT")) - y],
                   text=s_.get("CONTENT", ""), pero=s_.get("CONTENT", "")) for ix_, s_ in enumerate(tl.findall(ns + "String")) if s_.get("HPOS") is not None]
        L.append(dict(el=tl, box=[lx - x, ly - y, lx + lw - x, ly + lh - y], baseline=base, words=ws, text=" ".join(q["text"] for q in ws), foreign=tl in foreign))
    return L, foreign


def plain_line(l):
    return dict(id=l["el"].get("ID"), foreign=l["foreign"], box=l["box"], baseline=l["baseline"],
                words=[dict(box=q["box"], text=q["text"], idx=q["idx"]) for q in l["words"]])


def geometry(crop, L, W, H):
    """the table_matrix helpers on one table crop; `L` already carries the tightened boxes"""
    g = np.asarray(crop.convert("L"))
    hs = sorted(l["box"][3] - l["box"][1] for l in L) or [10]
    mh = max(6.0, float(hs[len(hs) // 2]))
    P = TM.P
    blk = max(15, int(P["BIN_BLOCK_FRAC"] * mh) | 1)
    ink = (cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, blk, P["BIN_C"]) > 0).astype(np.uint8)
    sl_ink = TM._slant(ink)
    # the rotated ink, rules and lattice test of _build_dw
    ink0 = cv2.warpAffine(ink, cv2.getRotationMatrix2D((W / 2, H / 2), sl_ink, 1.0), (W, H), flags=cv2.INTER_NEAREST)
    hr0 = cv2.morphologyEx(cv2.morphologyEx(ink0, cv2.MORPH_CLOSE, np.ones((1, 3), np.uint8)), cv2.MORPH_OPEN, np.ones((1, max(3, int(P["HRULE_FRAC"] * W))), np.uint8))
    vr0 = cv2.morphologyEx(cv2.morphologyEx(ink0, cv2.MORPH_CLOSE, np.ones((3, 1), np.uint8)), cv2.MORPH_OPEN, np.ones((max(int(P["VRULE_MIN_LH"] * mh), int(P["VRULE_FRAC"] * H)), 1), np.uint8))
    lat = TM._lattice(hr0, vr0, mh, W, H)
    cv_, n_ = TM.curvature(L, W, mh)
    out = dict(mh=mh, ink=dig(ink), slant_ink=sl_ink, slant_words=TM._slant_words(L, W, H), ink0=dig(ink0), hr0=dig(hr0), vr0=dig(vr0),
               lattice=lat, curvature=[cv_, n_], pitch=TM._pitch(L, mh), row_points=TM._row_points(L, mh), line_points=TM._line_points(L))
    xs = np.linspace(0, W, 7); ys = np.linspace(0, H, 5)
    gx, gy = np.meshgrid(xs, ys)
    for name, fn in (("drift", TM.drift_field), ("chain", TM.chain_field)):
        r = fn(crop, L, W, H, mh)
        out[name] = None if r is None else dict(
            range=r[1], third=(r[2] if name == "drift" else [list(map(float, k)) for k in r[2]]), pitch=r[3],
            xs=xs, ys=ys, dy=np.asarray(r[0](gx, gy)))
    return out


def bits(a):
    """a 0/1 plane, bit-packed, as hex"""
    return np.packbits(np.ascontiguousarray(a).ravel()).tobytes().hex()


def synthetic():
    """inputs the real crops do not reach: a ruled lattice, lattice cells, runs, a slanted ink plane, slanted lines"""
    rng = np.random.default_rng(11)
    out = {}
    out["runs"] = [dict(mask=m, runs=TM._runs(np.array(m, dtype=bool))) for m in
                   ([], [0], [1], [1, 1, 0, 1], [0, 0, 1, 1, 1, 0, 1, 0], [1] * 9, [0] * 5)]
    # a lattice: 5 horizontal and 4 vertical rules, evenly spaced, with a little jitter in the thickness
    W, H, mh = 400, 300, 20.0
    hr = np.zeros((H, W), np.uint8); vr = np.zeros((H, W), np.uint8)
    for y in (10, 70, 130, 190, 250):
        hr[y:y + 2, 5:395] = 1
    for x in (10, 140, 270, 390):
        vr[5:295, x:x + 2] = 1
    out["lattice"] = [dict(w=W, h=H, mh=mh, hr=bits(hr), vr=bits(vr), result=TM._lattice(hr, vr, mh, W, H))]
    vr2 = vr.copy(); vr2[:, 262:272] = 1; vr2[:, 140:160] = 1   # uneven bands: the coefficient of variation gate
    out["lattice"].append(dict(w=W, h=H, mh=mh, hr=bits(hr), vr=bits(vr2), result=TM._lattice(hr, vr2, mh, W, H)))
    out["lattice"].append(dict(w=W, h=H, mh=mh, hr=bits(hr), vr=bits(np.zeros_like(vr)), result=TM._lattice(hr, np.zeros_like(vr), mh, W, H)))
    words = [dict(text=t, _b=b) for t, b in [("a", [12, 12, 50, 30]), ("", [150, 20, 200, 40]), ("b", [280, 75, 300, 90]), ("c", [-5, 140, 8, 160]),
                                              ("d", [380, 260, 399, 290]), ("e", [100, 310, 120, 330]), ("f", [60, 12, 70, 30])]]
    ys, xs, G = TM._lattice_cells(words, [10, 70, 130, 190, 250], [10, 140, 270, 390], W, H, mh)
    out["lattice_cells"] = [dict(w=W, h=H, words=[[w["text"], w["_b"]] for w in words], ys_in=[10, 70, 130, 190, 250], xs_in=[10, 140, 270, 390],
                                 ys=ys, xs=xs, cells=[[r, c, [words.index(w) for w in ws]] for (r, c), ws in sorted(G.items())])]
    # a plane slanted by a known angle: text-like dashes along lines rotated 1.3 degrees
    Hs, Ws = 400, 520
    img = np.zeros((Hs, Ws), np.uint8)
    for y0 in range(30, Hs - 30, 24):
        for x0 in range(20, Ws - 80, 60):
            if rng.random() < 0.8:
                cv2.line(img, (x0, y0), (x0 + 40, int(y0 + 40 * math.tan(math.radians(1.3)))), 1, 3)
    out["slant"] = [dict(w=Ws, h=Hs, ink=bits(img), result=TM._slant(img))]
    img2 = (rng.random((900, 320)) < 0.2).astype(np.uint8)   # a larger plane: the 800 px downscale
    out["slant"].append(dict(w=320, h=900, ink=bits(img2), result=TM._slant(img2)))
    # lines on a slope, for _slant_words / curvature / _row_points / _pitch / _line_points
    def mk(slope, curve, n=14, W=600):
        L = []
        for i in range(n):
            y = 20 + i * 30
            ws = []
            for j in range(6):
                xc = 30 + j * 95
                yy = y + slope * xc + curve * (xc - W / 2) ** 2 / 1000
                ws.append(dict(box=[xc - 30, yy - 12, xc + 30, yy + 12], text=["uno", "dos", "1.234", "''", "....", "tres"][j]))
            base = [[xc, yb] for xc, yb in [(0, y), (W / 2, y + slope * W / 2), (W, y + slope * W)]]
            L.append(dict(box=[0, y - 12, W, y + 12 + slope * W], baseline=base if i % 2 else [], words=ws))
        return L
    out["lines"] = []
    for slope, curve in [(0.02, 0.0), (-0.015, 0.0), (0.0, 0.05), (0.01, -0.04)]:
        L = mk(slope, curve)
        mh = max(6.0, 24.0)
        out["lines"].append(dict(w=600, h=480, lines=L, mh=mh, slant_words=TM._slant_words(L, 600, 480), curvature=TM.curvature(L, 600, mh), pitch=TM._pitch(L, mh),
                                 row_points=TM._row_points(L, mh), line_points=TM._line_points(L)))
    return out


def tm_lines(L):
    """the lines as table_matrix takes them, every word carrying `wid` (line:word) so the output cells can name their words"""
    return [dict(box=list(l["box"]), baseline=[list(p) for p in l["baseline"]],
                 words=[dict(box=list(q["box"]), text=q["text"], wid=f"{i}:{j}") for j, q in enumerate(l["words"])]) for i, l in enumerate(L)]


def cell_json(c):
    return dict(row_nums=c["row_nums"], column_nums=c["column_nums"], polygon=c["polygon"], bbox=c["bbox"], words=[w["wid"] for w in c["words"]])


def run_matrix(crop, L, qk):
    """_build_one (straight and not) and build on one crop, cells and the whole info dict"""
    W, H = crop.size
    out = {}
    for name, fn in (("one_straight", lambda: TM._build_one(crop, tm_lines(L), W, H, qk, straight=True)),
                     ("one", lambda: TM._build_one(crop, tm_lines(L), W, H, qk)),
                     ("build", lambda: TM.build(crop, tm_lines(L), W, H, qk))):
        cells, info = fn()
        out[name] = dict(cells=None if cells is None else [cell_json(c) for c in cells], info=info)
    return out


def png_rgb(im):
    b = io.BytesIO()
    im.save(b, "PNG", optimize=True)
    return base64.b64encode(b.getvalue()).decode()


def synthetic_tables():
    """crops the fixture tables do not reach: a ruled lattice, a table without rules (Qwen prior down, up and absent), a slanted one,
    a curved one (chain dewarp), a header with group labels, and a two-column index (panels)"""
    from PIL import ImageDraw, ImageFont
    rng = np.random.default_rng(5)
    font = ImageFont.load_default(size=15)
    WORDS = ["Madrid", "Sevilla", "pesos", "Don", "Juan", "arroz", "trigo", "vino", "aceite", "total", "Cadiz", "Lugo", "harina", "tres"]

    def table(W, H, colx, nrows, pitch=34, top=14, rules=True, header=None, numcols=(), slope=0.0, wave=0.0, seed=0, hrules=False, leaders=False, skip=0.0):
        """a grid of words: columns start at colx; returns the PIL image, the lines (one per row and column, as PERO cuts a table) and the dy used"""
        r = np.random.default_rng(seed)
        im = Image.new("RGB", (W, H), (236, 233, 226)); d = ImageDraw.Draw(im)
        dyf = lambda x: slope * x + wave * math.sin(x / W * math.pi * 1.7)
        lines = []
        if rules:
            for x in colx[1:]:
                d.line([(x - 6, 0), (x - 6, H)], fill=(40, 40, 40), width=2)
            if hrules:
                d.line([(0, top - 4), (W, top - 4)], fill=(40, 40, 40), width=2)
        rows = ([header] if header else []) + [None] * nrows
        for ri, row in enumerate(rows):
            y0 = top + ri * pitch
            for ci, x in enumerate(colx):
                if row is None and r.random() < skip: continue
                txt = (row[ci] if row else (f"{int(r.integers(1, 9999))}" if ci in numcols else " ".join(r.choice(WORDS, int(r.integers(1, 3)))))) if (not row or ci < len(row)) else ""
                if not txt: continue
                if leaders and ci == 0 and row is None: txt += " ....."
                ws = []; xx = x
                for wd in txt.split():
                    wb = d.textbbox((0, 0), wd, font=font); ww = wb[2] - wb[0]
                    yy = y0 + dyf(xx + ww / 2) + float(np.round(r.uniform(-1.5, 1.5), 2))   # jitter: a slope of exactly 0 is rounding noise, and its sign is not portable
                    d.text((xx, yy), wd, fill=(30, 30, 30), font=font)
                    ws.append(dict(box=[float(xx), float(yy - 2), float(xx + ww), float(yy + 20)], text=wd, idx=len(ws)))
                    xx += ww + 8
                bl = [[ws[0]["box"][0], ws[0]["box"][3] - 4], [ws[-1]["box"][2], ws[-1]["box"][3] - 4]]
                lines.append(dict(box=[ws[0]["box"][0], min(q["box"][1] for q in ws), ws[-1]["box"][2], max(q["box"][3] for q in ws)], baseline=bl, words=ws, id=f"l{len(lines)}", foreign=False))
        return im, lines

    cases = []
    def add(name, im, lines, qks, **kw):
        cases.append(dict(name=name, im=im, lines=lines, qks=qks))

    # 1. lattice 4 rows x 3 columns, words inside the squares
    W, H = 420, 270
    im = Image.new("RGB", (W, H), (240, 238, 232)); d = ImageDraw.Draw(im)
    ys_ = [10, 70, 130, 190, 250]; xs_ = [10, 150, 290, 410]
    for y in ys_: d.line([(5, y), (415, y)], fill=(30, 30, 30), width=3)
    for x in xs_: d.line([(x, 5), (x, 255)], fill=(30, 30, 30), width=3)
    lines = []
    for ri in range(4):
        for ci in range(3):
            if (ri + ci) % 5 == 4: continue
            wd = WORDS[(ri * 3 + ci) % len(WORDS)]; x, y = xs_[ci] + 14, ys_[ri] + 22
            d.text((x, y), wd, fill=(30, 30, 30), font=font); wb = d.textbbox((0, 0), wd, font=font)
            b = [float(x), float(y - 2), float(x + wb[2] - wb[0]), float(y + 20)]
            lines.append(dict(box=b, baseline=[[b[0], b[3]], [b[2], b[3]]], words=[dict(box=b, text=wd, idx=0)], id=f"l{len(lines)}", foreign=False))
    add("lattice", im, lines, [None, 3])
    # 2. no rules: five columns of words and numbers; Qwen prior absent, lower, higher
    im, lines = table(640, 460, [20, 150, 300, 400, 520], 11, rules=False, numcols=(2, 3, 4), seed=1, skip=0.1)
    add("whitespace", im, lines, [None, 3, 7, 5])
    # 3. ruled table with a header ruler and a group label over two numeric columns, leader dots, a slight page slope
    im, lines = table(640, 470, [20, 170, 320, 440, 540], 10, rules=True, header=["Lugar", "Total", "Hombres", "Mujeres", "Niños"], numcols=(1, 2, 3, 4), seed=2, hrules=True, leaders=True)
    d = ImageDraw.Draw(im); d.line([(0, 14 + 34 - 4), (640, 14 + 34 - 4)], fill=(40, 40, 40), width=2)
    add("ruled_header", im, lines, [None, 5])
    # 4. slanted rows (slope 0.02) without rules: the slant is read from the text lines
    im, lines = table(640, 500, [20, 150, 300, 400, 520], 12, rules=False, numcols=(2, 3, 4), seed=3, slope=0.02)
    add("slanted", im, lines, [None])
    # 5. curved rows (a wave) with rules: the chain field dewarps
    im, lines = table(640, 500, [20, 150, 300, 400, 520], 12, rules=True, numcols=(1, 2, 3, 4), seed=4, wave=26.0)
    add("curved", im, lines, [None])
    # 6. a two-column index: the same columns twice, a gutter rule between
    W, H = 760, 460
    im, left = table(380, H, [10, 200], 11, rules=False, numcols=(1,), seed=6)
    im2, right = table(380, H, [10, 200], 11, rules=False, numcols=(1,), seed=7)
    full = Image.new("RGB", (W, H), (236, 233, 226)); full.paste(im, (0, 0)); full.paste(im2, (380, 0)); dd = ImageDraw.Draw(full); dd.line([(380, 0), (380, H)], fill=(40, 40, 40), width=3)
    for l in right:
        l["box"][0] += 380; l["box"][2] += 380; l["baseline"] = [[p[0] + 380, p[1]] for p in l["baseline"]]
        for q in l["words"]: q["box"][0] += 380; q["box"][2] += 380
    add("two_column_index", full, left + right, [None])
    out = []
    for c in cases:
        for qk in c["qks"]:
            L = c["lines"]
            out.append(dict(name=c["name"], qk=qk, crop_png=png_rgb(c["im"]), lines=[dict(id=l["id"], foreign=False, box=l["box"], baseline=l["baseline"],
                            words=[dict(box=q["box"], text=q["text"], idx=q["idx"]) for q in l["words"]]) for l in L], **run_matrix(c["im"], L, qk)))
    return out


def main():
    sel = json.load(open(FX / "selection.json"))
    pids = [f"{c['theme']}__{c['issue_uuid']}__p{int(c['page']):04d}" for c in sel]
    syn = synthetic()
    for pid in pids:
        abbr = json.load(open(FX / f"recorded/{pid}.pass.abbr.json"))
        calls = json.load(open(FX / f"recorded/{pid}.tables.model_calls.json"))
        answers = [json.loads(c["response"]["choices"][0]["message"]["content"]) for c in calls]
        root = ET.fromstring(abbr["alto"].encode("utf-8"))
        ns = root.tag.split("}")[0] + "}"
        blocks = [b for b in root.iter(ns + "TextBlock") if (b.get("TYPE") or "") == "table" and len(b.findall(ns + "TextLine")) >= T_MIN_LINES]
        out = dict(pid=pid, opencv=cv2.__version__, tables=[], synthetic=syn if pid == pids[0] else None)
        mx_tables = []
        assert len(blocks) == len(answers), (pid, len(blocks), len(answers))
        im = Image.open(FX / f"pages/{pid}.jpg").convert("RGB") if blocks else None
        expected = []
        for k, b in enumerate(blocks):
            x, y, w, h = (int(float(b.get(a))) for a in ("HPOS", "VPOS", "WIDTH", "HEIGHT"))
            crop = im.crop((x, y, x + w, y + h))
            L, foreign = gather(root, b, x, y, w, h, ns)
            before = [[list(q["box"]) for q in l["words"]] for l in L]
            ink_ = NS["_text_ink"](crop, L)
            tightened = 0
            for l_ in L:
                for q in l_["words"]:
                    tb_ = NS["_ink_box"](ink_, q["box"])
                    if tb_ is not None and tb_ != q["box"]:
                        q["box"] = tb_; q["tight"] = True; tightened += 1
            # the String boxes table_pass writes for tightened words (the original box bounds them), for the after_pass check
            for l_ in L:
                for q in l_["words"]:
                    if q.get("tight"):
                        o_ = [float(q["el"].get(k_)) for k_ in ("HPOS", "VPOS", "WIDTH", "HEIGHT")]
                        nx0 = max(o_[0], round(q["box"][0] + x)); ny0 = max(o_[1], round(q["box"][1] + y)); nx1 = min(o_[0] + o_[2], round(q["box"][2] + x)); ny1 = min(o_[1] + o_[3], round(q["box"][3] + y))
                        if nx1 > nx0 and ny1 > ny0:
                            expected.append((q["text"], int(nx0), int(ny0), int(nx1 - nx0), int(ny1 - ny0)))
                        else:
                            expected.append((q["text"], int(o_[0]), int(o_[1]), int(o_[2]), int(o_[3])))
                    else:
                        expected.append((q["text"], int(float(q["el"].get("HPOS"))), int(float(q["el"].get("VPOS"))), int(float(q["el"].get("WIDTH"))), int(float(q["el"].get("HEIGHT")))))
            t = dict(id=b.get("ID"), k=k, x=x, y=y, w=w, h=h, crop_png=png(np.asarray(crop.convert("L"))),
                     lines=[plain_line(l) for l in L], boxes_before=before,
                     boxes_after=[[list(q["box"]) for q in l["words"]] for l in L], tight=[[bool(q.get("tight")) for q in l["words"]] for l in L],
                     words_tightened=tightened, text_ink=dig(ink_), qk=int(answers[k]["columns"]), geom=geometry(crop, L, w, h))
            out["tables"].append(t)
            mx_tables.append(dict(id=b.get("ID"), k=k, qk=t["qk"], crop_png=png_rgb(crop), **run_matrix(crop, L, t["qk"])))
        # the tightened String boxes against the recorded pass output: every String in a table cell, as a multiset
        if blocks:
            after = ET.parse(FX / f"oracle/{pid}.tables.after_pass.alto.xml").getroot()
            got = sorted((s.get("CONTENT"), int(s.get("HPOS")), int(s.get("VPOS")), int(s.get("WIDTH")), int(s.get("HEIGHT")))
                         for tb in after.iter(ns + "TextBlock") if (tb.get("TYPE") or "") == "table_cell" for s in tb.iter(ns + "String"))
            want = sorted(e for e in expected if True)
            # strings of table lines only: the expected multiset also holds every foreign line's strings, which are in cells too
            out["after_pass"] = dict(strings_in_cells=len(got), strings_expected=len(want), equal=got == want)
            print(pid, "after_pass multiset equal:", got == want, len(got), len(want))
        (FX / f"oracle/{pid}.tables.grid.json").write_text(json.dumps(clean(out)))
        if mx_tables:
            (FX / f"oracle/{pid}.tables.matrix.json").write_text(json.dumps(clean(dict(pid=pid, opencv=cv2.__version__, tables=mx_tables))))
    (FX / "oracle/tables_matrix_synthetic.json").write_text(json.dumps(clean(dict(opencv=cv2.__version__, cases=synthetic_tables()))))
    print("done", cv2.__version__)


if __name__ == "__main__":
    main()
