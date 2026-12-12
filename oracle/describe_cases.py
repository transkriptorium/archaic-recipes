#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==12.3.0", "lxml"]
# ///
"""Reproducible Python oracle for the describe transform on hand-made pages (CPU only, run locally).

  uv run oracle/describe_cases.py     # writes fixtures/bne/oracle/describe_cases.json and describe_*.png

describe_shard.py runs as it is, on one page in images mode (how pass_service.py runs it), with vLLM, pyarrow and the vLLM client stubbed: the
"model" answers from the table below and keeps every request it was sent (prompt, token limit, size and sha256 of the crop's pixels).
Cases: caption pairing by gap, the facing-page strip left out, lettering replies of every shape, a page text past the 6000-character cap,
a crop over the pixel budget (DESC_MAX_LEN=4097, so the Lanczos downscale and the `downscaled` flag), a page without illustrations, a page id
that needs sanitising. The recorded fixture pages (recorded/<pid>.describe.*) are compared by tests/parity_describe.rs on their own.
"""
import hashlib, json, os, pathlib, runpy, sys, tempfile, types
from PIL import Image, ImageDraw

REPO = pathlib.Path(__file__).resolve().parent.parent
BNE = REPO / "services/passes/bne"
OUT = REPO / "fixtures/bne/oracle"
NS = "http://www.loc.gov/standards/alto/ns-v4#"
sys.path.insert(0, str(BNE)); sys.path.insert(0, str(REPO / "services/models/bne"))


def line(i, x, y, w, h, text):
    ss = "".join(f'<String CONTENT="{t}" HPOS="{x}" VPOS="{y}" WIDTH="{w}" HEIGHT="{h}"/>' for t in text.split(" "))
    return f'<TextLine ID="l{i}" HPOS="{x}" VPOS="{y}" WIDTH="{w}" HEIGHT="{h}">{ss}</TextLine>'


def block(i, typ, x, y, w, h, lines):
    return f'<TextBlock ID="b{i}" TYPE="{typ}" HPOS="{x}" VPOS="{y}" WIDTH="{w}" HEIGHT="{h}">{"".join(lines)}</TextBlock>'


def ill(i, x, y, w, h):
    return f'<Illustration ID="i{i}" TYPE="image" HPOS="{x}" VPOS="{y}" WIDTH="{w}" HEIGHT="{h}"/>'


def alto(w, h, body):
    return f"<?xml version='1.0' encoding='UTF-8'?>\n<alto xmlns=\"{NS}\"><Layout><Page WIDTH=\"{w}\" HEIGHT=\"{h}\"><PrintSpace>{body}</PrintSpace></Page></Layout></alto>"


def image(name, w, h):
    im = Image.new("RGB", (w, h), (235, 230, 220)); d = ImageDraw.Draw(im)
    for k in range(0, w, 7):   # a gradient with edges, so a resampled crop is not flat
        d.line((k, 0, k, h), fill=(k * 255 // w, (k * 7) % 256, 255 - k * 255 // w))
    for k in range(12):
        d.rectangle((10 + 31 * k, 20 + 17 * k, 60 + 31 * k, 70 + 17 * k), outline=(0, 0, 0), width=2)
    im.save(OUT / f"describe_{name}.png", optimize=True)


def stub(name, **kw): sys.modules[name] = types.SimpleNamespace(**kw)


class Out:
    def __init__(self, text, n_in, n_out):
        self.prompt_token_ids = [0] * n_in
        self.outputs = [types.SimpleNamespace(text=text, token_ids=[0] * n_out, logprobs=None)]


def run(name, key, alto_xml, img, desc, lt, env=None):
    calls, replies = [], [desc, lt]

    class Llm:
        def __init__(self, *a, **k): pass
        def chat(self, msgs, sps, use_tqdm=False):
            rs = replies.pop(0); assert len(rs) == len(msgs), (len(rs), len(msgs))
            for m in msgs:
                im = m[0]["content"][0]["image_pil"]
                calls.append(dict(text=m[0]["content"][1]["text"], max_tokens=sps["max_tokens"], size=list(im.size), sha256=hashlib.sha256(im.convert("RGB").tobytes()).hexdigest()))
            return [Out(*r) for r in rs]

    stub("vllm", __version__="stub", LLM=Llm, SamplingParams=lambda **k: k); stub("vllm_client", ServiceLLM=Llm)
    stub("pyarrow"); stub("pyarrow.parquet"); sys.modules["pyarrow"].parquet = sys.modules["pyarrow.parquet"]
    safe = "".join(c if c.isalnum() and c.isascii() or c in "._-" else "_" for c in key)
    with tempfile.TemporaryDirectory() as d:
        od, imgs = pathlib.Path(d, "od"), pathlib.Path(d, "img"); od.mkdir(); imgs.mkdir()
        (od / f"{safe}.alto.xml").write_text(alto_xml, encoding="utf-8")
        Image.open(OUT / f"describe_{img}.png").save(imgs / f"{safe}.png")
        for k in [k for k in os.environ if k.startswith(("DESC_", "ZONES", "REFLAG", "RESCORE", "PAGES_ONLY", "MIN_ZONE"))]: del os.environ[k]
        os.environ.update(PRINTAIC_ROOT=d, DESC_IMAGES=str(imgs), SERVICE_URL="http://stub", **(env or {}))
        sys.argv = ["describe_shard.py", str(od), "-", safe.split("__")[0]]
        try: runpy.run_path(str(BNE / "describe_shard.py"), run_name="describe_oracle")
        except SystemExit as e: assert not e.code, e.code
        recs = [json.loads(l) for l in open(od / "descriptions.jsonl") if l.strip()]
        for k in ("DESC_IMAGES", "SERVICE_URL", "PRINTAIC_ROOT", *(env or {})): os.environ.pop(k, None)
        after = (od / f"{safe}.alto.xml").read_text(encoding="utf-8")
        assert after == alto_xml
        return dict(name=name, key=key, alto=alto_xml, image=f"describe_{img}.png", max_len=int((env or {}).get("DESC_MAX_LEN", 49152)),
                    desc=[list(r) for r in desc], lt=[list(r) for r in lt], records=recs, calls=calls)


LONG = [line(i, 20, 30 + 12 * i, 360, 10, f"Linea {i} de texto corrido sobre Pedro Gomez y el mercado de Valladolid, con palabras de relleno largas {i}") for i in range(70)]
cases = []

image("page", 400, 600)
a = "".join([
    block(1, "text", 20, 330, 360, 60, [line(1, 20, 330, 360, 14, "Nueva York vende maquinas"), line(2, 20, 350, 360, 14, "Don Luis Diez en Londres")]),
    block(2, "figure_title", 40, 305, 200, 30, [line(3, 40, 305, 200, 12, "Fig. 1. El taller"), line(4, 40, 320, 200, 12, "de Gumersindo Azcarate")]),
    block(3, "figure_title", 40, 20, 200, 20, [line(5, 40, 20, 200, 12, "Pie lejano de otra figura")]),
    block(4, "neighbour_page", 380, 100, 20, 200, [line(6, 380, 100, 20, 12, "Franja de la pagina vecina Zutano")]),
    block(5, "text", 20, 460, 360, 40, [line(7, 20, 460, 360, 14, "El 12 de marzo de 1850 en Madrid"), line(8, 20, 478, 360, 14, "texto lejano sin pie")]),
    ill(1, 40, 100, 200, 200), ill(2, 100, 520, 150, 60),
])
cases.append(run("captions", "mi tema__u/1__p0001", alto(400, 600, a), "page",
                 [("La ilustración muestra a Pedro Gómez en Londres el 31 de abril de 1850, junto a Luis Diez.", 1234, 20), ("  Dos figuras en Nueva York y Viena, siglo XIX. Acompaña a Federico Zutano.\n", 987, 31)],
                 [("RANSOMES & SIMS\nIPSWICH", 50, 8), ("No lettering visible", 40, 4)]))
for k, lts in enumerate([["nothing"], ["A"], ["a" * 30 + " fin"], ["  Hola \n mundo  "], ["— .. —"], ["Without any text here"], ["Texto"]]):
    cases.append(run(f"lettering{k}", "tema__u__p0002", alto(400, 600, ill(1, 40, 100, 100, 100)), "page", [("Una figura.", 10, 3)], [(lts[0], 5, 1)]))

b = block(9, "text", 20, 30, 360, 840, LONG) + ill(1, 40, 20, 100, 100)
cases.append(run("long_context", "tema__u__p0003", alto(400, 1000, b), "page", [("Pedro Gomez y el mercado.", 99, 5)], [("MERCADO", 9, 2)]))

cases.append(run("downscaled", "tema__u__p0004", alto(400, 600, ill(1, 20, 30, 100, 80) + ill(2, 150, 30, 20, 20)), "page",
                 [("Grande.", 11, 2), ("Pequena.", 12, 2)], [("TEXTO", 5, 1), ("", 5, 0)], env={"DESC_MAX_LEN": "4097"}))
cases.append(run("no_illustrations", "tema__u__p0005", alto(400, 600, block(1, "text", 20, 20, 200, 20, [line(1, 20, 20, 200, 14, "solo texto")])), "page", [], []))
(OUT / "describe_cases.json").write_text(json.dumps(cases, ensure_ascii=False, indent=1), encoding="utf-8")
for c in cases:
    print(c["name"], len(c["records"]), [r["ungrounded"] for r in c["records"]], [r["region_text"] for r in c["records"]], c.get("calls") and c["calls"][0]["size"])
