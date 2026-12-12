#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["opencv-python-headless==4.13.0.92", "numpy==2.4.4", "pillow==12.3.0", "lxml"]
# ///
"""Reproducible Python oracle for the whole tables pass (table_pass.py then table_comillas.py), CPU only, run locally.

  uv run oracle/tables_cases.py     # writes fixtures/bne/oracle/<pid>.tables.reproducible.{alto.xml,stats.json}, tables_cases.json, tables_page.png

Run with Python 3.13, opencv-python-headless 4.13.0.92, numpy 2.4.4, pillow 12.3.0. The recording in recorded/<pid>.pass.tables.json comes from a
host whose numpy/BLAS differs: on p0016 its seams sit up to 2 px from this run (nothing in the local stack moves it), so it is kept as evidence and
this run is the oracle the Rust output must equal byte for byte on Pillow's pixels.

table_pass.py runs as it is with vLLM, its client and pyarrow stubbed: the "model" answers the Qwen column-prior calls from the recorded replies
(or from a table, for the hand-made pages). Also: the table_comillas.py cases (small hand-made cell pages) and the hand-made page whose block
falls back to plain lines. tables_page.png is p0016 with everything outside the table frames blacked out (the pass only reads those crops).
"""
import json, os, pathlib, runpy, shutil, subprocess, sys, tempfile, types
from lxml import etree as ET
from PIL import Image

REPO = pathlib.Path(__file__).resolve().parent.parent
BNE = REPO / "services/passes/bne"
FX = REPO / "fixtures/bne"
sys.path.insert(0, str(BNE)); sys.path.insert(0, str(REPO / "services/models/bne"))


class Out:
    def __init__(self, text, n):
        self.prompt_token_ids = [0] * n
        self.outputs = [types.SimpleNamespace(text=text, token_ids=[], logprobs=None)]


def install(answers):
    it = iter(answers)

    class Llm:
        def __init__(self, *a, **k): pass
        def chat(self, msgs, sps): return [Out(*next(it))]

    def stub(name, **kw): sys.modules[name] = types.SimpleNamespace(**kw)
    stub("vllm", SamplingParams=lambda **k: k); stub("vllm.sampling_params", StructuredOutputsParams=lambda **k: k)
    stub("vllm_client", ServiceLLM=Llm); stub("pyarrow"); stub("pyarrow.parquet")
    sys.modules["pyarrow"].parquet = sys.modules["pyarrow.parquet"]


def run(key, alto, image_path, answers, env=None):
    for k in ("table_pass", "table_matrix", "table_grid"): sys.modules.pop(k, None)
    install(answers)
    with tempfile.TemporaryDirectory() as d:
        od, imgs = pathlib.Path(d, "od"), pathlib.Path(d, "img"); od.mkdir(); imgs.mkdir()
        (od / f"{key}.alto.xml").write_text(alto, encoding="utf-8")
        shutil.copy(image_path, imgs / (key + pathlib.Path(image_path).suffix))
        os.environ["TABLE_TEXT"] = "line"
        sys.argv = ["table_pass.py", str(od), "--images", str(imgs), "--theme", key.split("__")[0]]
        try: runpy.run_path(str(BNE / "table_pass.py"), run_name="table_pass_oracle")
        except SystemExit as e: assert not e.code, e.code
        after = (od / f"{key}.alto.xml").read_text(encoding="utf-8")
        e = dict(os.environ, **(env or {}))
        subprocess.run([sys.executable, "-I", str(BNE / "table_comillas.py"), str(od)], check=True, env={k: v for k, v in e.items() if k != "PYTHONPATH"}, capture_output=True)
        stats = json.load(open(od / "table_stats.json")); stats.pop("wall_s")
        stats["comillas"] = json.load(open(od / "comillas_stats.json"))
        return (od / f"{key}.alto.xml").read_text(encoding="utf-8"), after, stats


NS = "http://www.loc.gov/standards/alto/ns-v4#"
OUT = FX / "oracle"
for f in sorted((FX / "recorded").glob("*.pass.abbr.json")):
    pid = f.name[: -len(".pass.abbr.json")]
    alto = json.load(open(f))["alto"]
    calls = json.load(open(FX / f"recorded/{pid}.tables.model_calls.json"))
    answers = [(c["response"]["choices"][0]["message"]["content"], c["response"]["usage"]["prompt_tokens"]) for c in calls]
    final, _after, stats = run(pid, alto, FX / f"pages/{pid}.jpg", answers)
    (OUT / f"{pid}.tables.reproducible.alto.xml").write_text(final, encoding="utf-8")
    (OUT / f"{pid}.tables.reproducible.stats.json").write_text(json.dumps(stats, ensure_ascii=False, indent=1), encoding="utf-8")
    if stats["table_blocks"]:   # the page with the nine tables: only the table frames are read
        root = ET.fromstring(alto.encode()); im = Image.open(FX / f"pages/{pid}.jpg").convert("RGB"); canvas = Image.new("RGB", im.size)
        for b in root.iter("{%s}TextBlock" % NS):
            if b.get("TYPE") == "table" and len(b.findall("{%s}TextLine" % NS)) >= 20:
                x, y, w, h = (int(float(b.get(a))) for a in ("HPOS", "VPOS", "WIDTH", "HEIGHT"))
                canvas.paste(im.crop((x, y, x + w, y + h)), (x, y))
        canvas.save(OUT / "tables_page.png", optimize=True)
        print(pid, "tables_page.png", (OUT / "tables_page.png").stat().st_size)

# the hand-made page whose table block falls back (a single column), Qwen answering 1 and then 3 columns
def line(i, w):
    y = 20 + 20 * i
    return (f'<TextLine ID="l{i}" HPOS="30" VPOS="{y}" WIDTH="60" HEIGHT="16" BASELINE="30,{y + 14} 90,{y + 14}"><Shape><Polygon POINTS="30,{y} 90,{y} 90,{y + 16} 30,{y + 16}"/></Shape>'
            f'<String CONTENT="{w}" HPOS="30" VPOS="{y}" WIDTH="60" HEIGHT="16" WC="0.90"/></TextLine>')
PAGE = ("<?xml version='1.0' encoding='UTF-8'?>\n" f'<alto xmlns="{NS}"><Layout><Page WIDTH="400" HEIGHT="600"><PrintSpace>'
        '<TextBlock ID="b0" TYPE="table" HPOS="20" VPOS="10" WIDTH="200" HEIGHT="440">' + "".join(line(i, f"palabra{i}") for i in range(20))
        + "</TextBlock></PrintSpace></Page></Layout></alto>")
Image.new("RGB", (400, 600), (255, 255, 255)).save(OUT / "tables_hand.png")
cases = {"gate": []}
for k in (1, 3):
    ans = [(json.dumps({"columns": k, "boundaries": [] if k == 1 else [300, 600]}), 7)]
    final, after, stats = run("p__u__p0001", PAGE, OUT / "tables_hand.png", ans)
    cases["gate"].append({"columns": k, "input": PAGE, "alto": final, "stats": stats})

# hand-made three-column tables that reach the branches the fixture page does not: a block the fit converts with lines of other blocks
# inside its frame (foreign lines, emptied lines and blocks) and a String without HPOS (word loss). An empty frame is not a case: the Python
# raises in cv2 before it counts anything, and the Rust refuses it the same way
def tline(i, y, ws, hpos=True):
    # the words sit on slightly different levels: a perfectly flat row has a slope that is rounding noise, whose sign differs between LAPACK and the Rust fit
    ss = "".join(f'<String CONTENT="{t}" {"HPOS=%s " % chr(34) + str(x) + chr(34) if hpos else ""} VPOS="{y + (7 * y // 30 + k) % 3 - 1}" WIDTH="60" HEIGHT="18" WC="0.90"/>' for k, (t, x) in enumerate(ws))
    return (f'<TextLine ID="{i}" HPOS="20" VPOS="{y}" WIDTH="340" HEIGHT="18" BASELINE="20,{y + 16} 360,{y + 16}"><Shape><Polygon POINTS="20,{y} 360,{y} 360,{y + 18} 20,{y + 18}"/></Shape>{ss}</TextLine>')

def fline(i, y):   # a one-word line of another block, in the gap between the first two columns
    return (f'<TextLine ID="{i}" HPOS="100" VPOS="{y}" WIDTH="60" HEIGHT="18" BASELINE="100,{y + 16} 160,{y + 16}"><Shape><Polygon POINTS="100,{y} 160,{y} 160,{y + 18} 100,{y + 18}"/></Shape>'
            f'<String CONTENT="{i}" HPOS="100" VPOS="{y}" WIDTH="60" HEIGHT="18" WC="0.90"/></TextLine>')


def hand_table(rows=24, foreign=False, nohpos=False, frame=(10, 10, 360, 760)):
    ls = []
    for r in range(rows):
        y = 20 + 30 * r
        ws = [(f"a{r}", 20), (f"bb{r}", 160), (f"{r}0{r}", 300)]
        ls.append(tline(f"t{r}", y, ws, hpos=not (nohpos and r == 3)))
    x, y, w, h = frame
    out = f'<TextBlock ID="tb" TYPE="table" HPOS="{x}" VPOS="{y}" WIDTH="{w}" HEIGHT="{h}">' + "".join(ls) + "</TextBlock>"
    if foreign:   # f0: two lines inside the frame (the block empties); f1: one inside, one outside (the block stays)
        out += ('<TextBlock ID="f0" TYPE="text" HPOS="100" VPOS="22" WIDTH="60" HEIGHT="80">' + fline("fa", 22) + fline("fb", 82) + "</TextBlock>"
                + '<TextBlock ID="f1" TYPE="text" HPOS="100" VPOS="292" WIDTH="60" HEIGHT="720">' + fline("fc", 292) + fline("fd", 1000) + "</TextBlock>")
    return ("<?xml version='1.0' encoding='UTF-8'?>\n" f'<alto xmlns="{NS}"><Layout><Page WIDTH="400" HEIGHT="800"><PrintSpace>' + out + "</PrintSpace></Page></Layout></alto>")

def hand_image(name):
    im = Image.new("RGB", (400, 800), (255, 255, 255))
    from PIL import ImageDraw
    d = ImageDraw.Draw(im)
    for r in range(24):
        for x in (20, 160, 300):
            d.rectangle((x + 2, 20 + 30 * r + 3, x + 40, 20 + 30 * r + 14), fill=(0, 0, 0))
    im.save(OUT / f"tables_hand_{name}.png", optimize=True)

ANS3 = (json.dumps({"columns": 3, "boundaries": [330, 660]}), 7)
cases["pages"] = []
for name, kw in (("converts", {}), ("foreign", {"foreign": True}), ("word_loss", {"nohpos": True})):
    hand_image(name)
    page = hand_table(**kw)
    final, after, stats = run("p__u__p0001", page, OUT / f"tables_hand_{name}.png", [ANS3])
    cases["pages"].append({"name": name, "input": page, "alto": final, "stats": stats})
    print(name, {k: v for k, v in stats.items() if k.startswith(("fallback", "tables_conv", "foreign", "cells_w", "qwen_col_err"))})

# table_comillas.py on hand-made cell pages
def cell(i, words, x=100, w=100):
    ss = "".join(f'<String CONTENT="{t.replace('"', '&quot;')}" HPOS="{px}" VPOS="10" WIDTH="8" HEIGHT="10"/>' for t, px in words)
    return f'<TextBlock ID="c{i}" TYPE="table_cell" HPOS="{x}" VPOS="10" WIDTH="{w}" HEIGHT="20"><TextLine ID="t{i}" HPOS="{x}" VPOS="10" WIDTH="{w}" HEIGHT="20">{ss}</TextLine></TextBlock>'
CELLS = [
    [('"', 146)], [('"', 102)], [("”", 190), ("”", 120)], [("id.", 110)], [("Idem", 110)], [("ídem.", 110)], [("IDEM........", 110)],
    [("—", 105), ("de", 120), ("China", 150)], [("—de", 105), ("China", 150)], [("—", 105)], [("a", 105), ('"', 150)], [("hola", 105)], [("'", 110), (",", 140)],
]
CP = ("<?xml version='1.0' encoding='UTF-8'?>\n" f'<alto xmlns="{NS}"><Description/><Layout><Page WIDTH="400" HEIGHT="600"><PrintSpace>'
      + "".join(cell(i, c) for i, c in enumerate(CELLS)) + "</PrintSpace></Page></Layout></alto>")
cases["comillas"] = []
for qm, ec in (("0.5", "0.5"), ("0.2", "0.7")):
    with tempfile.TemporaryDirectory() as d:
        (pathlib.Path(d) / "p.alto.xml").write_text(CP, encoding="utf-8")
        env = dict(os.environ, QUOTE_MIDDLE_FRAC=qm, EDGE_QUOTE_CONF=ec)
        subprocess.run([sys.executable, "-I", str(BNE / "table_comillas.py"), d], check=True, env=env, capture_output=True)
        cases["comillas"].append({"quote_middle_frac": float(qm), "edge_quote_conf": float(ec), "alto": (pathlib.Path(d) / "p.alto.xml").read_text(encoding="utf-8"),
                                  "stats": json.load(open(pathlib.Path(d) / "comillas_stats.json"))})
cases["comillas_input"] = CP
(OUT / "tables_cases.json").write_text(json.dumps(cases, ensure_ascii=False, indent=1), encoding="utf-8")
print([c["stats"] for c in cases["gate"]]); print([c["stats"] for c in cases["comillas"]])
