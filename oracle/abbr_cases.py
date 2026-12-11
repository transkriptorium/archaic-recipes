#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["numpy", "pillow", "lxml"]
# ///
"""Python oracle for hand-made abbr pages: the formula path, the gender write and the WC floor (CPU only, run locally).

  uv run oracle/abbr_cases.py     # writes fixtures/bne/oracle/abbr_cases.json

services/passes/bne/abbr_pass.py runs as it is, with vLLM, its client and the tolerant image decode replaced by stubs: the "model" answers
each line from a table, one token per character. Each case holds the input ALTO, the answers, ABBR_MIN_WC, and the ALTO and stats the
Python wrote.
"""
import json, os, pathlib, runpy, sys, tempfile, types

REPO = pathlib.Path(__file__).resolve().parent.parent
PASS = REPO / "services/passes/bne/abbr_pass.py"
from PIL import Image

NS = "http://www.loc.gov/standards/alto/ns-v4#"


def line(i, words):
    strs = "".join(f'<String CONTENT="{w}" HPOS="{10 + 12 * k}" VPOS="10" WIDTH="10" HEIGHT="20" WC="0.50"><Glyph CONTENT="{w[0]}"/></String>' for k, w in enumerate(words))
    return (f'<TextLine ID="l{i}" HPOS="10" VPOS="10" WIDTH="40" HEIGHT="20"><Shape><Polygon POINTS="10,10 50,10 50,30 10,30"/></Shape>{strs}</TextLine>')


LINES = [["S.", "M.", "hola"], ["D.", "Rosa"], ["Sr.", "Pérez"]]
ALTO = ("<?xml version='1.0' encoding='UTF-8'?>\n" f'<alto xmlns="{NS}"><Layout><Page WIDTH="100" HEIGHT="60"><PrintSpace><TextBlock>'
        + "".join(line(i, w) for i, w in enumerate(LINES)) + "</TextBlock></PrintSpace></Page></Layout></alto>")


def ans(text, *exps):
    return json.dumps({"text": text, "expansions": [{"word_idx": i, "abbr": a, "candidates": [{"expansion": e, "conf": c} for e, c in cs]} for i, a, cs in exps]},
                      ensure_ascii=False, separators=(",", ":"))


ANSWERS = {
    "S. M. hola": ans("S. M. hola", (1, "S.", [("Señor", 0.6)])),
    "D. Rosa": ans("D. Rosa", (1, "D.", [("Don", 0.4), ("Doña", 0.9)])),
    "Sr. Pérez": ans("Sr. Pérez", (1, "Sr.", [("Señor", 0.45), ("Sir", 0.45)])),
}


class Out:
    def __init__(self, t):
        ids = [ord(c) for c in t]
        self.outputs = [types.SimpleNamespace(text=t, token_ids=ids, logprobs=[{i: types.SimpleNamespace(logprob=-0.5)} for i in ids])]


class Llm:
    def __init__(self, *a): pass
    def get_tokenizer(self): return types.SimpleNamespace(decode=lambda ids, skip_special_tokens=True: "".join(map(chr, ids)))
    def chat(self, msgs, sps):
        return [Out(ANSWERS[next(p[len("This printed line reads: "):] for p in m[0]["content"][0]["text"].split("\n") if p.startswith("This printed line reads: "))]) for m in msgs]


def stub(name, **kw):
    sys.modules[name] = types.SimpleNamespace(**kw)


stub("vllm", SamplingParams=lambda **k: k)
stub("vllm.sampling_params", StructuredOutputsParams=lambda **k: k)
stub("vllm_client", ServiceLLM=Llm)
stub("img_safe", open_rgb=lambda data, key: (Image.new("RGB", (100, 60), (200, 200, 200)),))

cases = []
for min_wc in ("0.5", "0.9"):
    with tempfile.TemporaryDirectory() as d:
        od, imgs = pathlib.Path(d, "od"), pathlib.Path(d, "img")
        od.mkdir(); imgs.mkdir()
        (od / "p__u__p0001.alto.xml").write_text(ALTO, encoding="utf-8")
        (imgs / "p__u__p0001.jpg").write_bytes(b"x")
        os.environ["ABBR_MIN_WC"] = min_wc
        sys.argv = ["abbr_pass.py", str(od), "--images", str(imgs), "--theme", "p"]
        ns = runpy.run_path(str(PASS), run_name="abbr_pass_oracle")
        try:
            ns["main"]()
        except SystemExit as e:
            assert e.code == 0, e.code
        stats = json.load(open(od / "abbr_stats.json"))
        for k in ("wall_s", "s_per_page"):
            del stats[k]
        cases.append({"min_wc": float(min_wc), "alto": (od / "p__u__p0001.alto.xml").read_text(encoding="utf-8"), "stats": stats})
dst = REPO / "fixtures/bne/oracle/abbr_cases.json"
dst.write_text(json.dumps({"input": ALTO, "answers": ANSWERS, "cases": cases}, ensure_ascii=False, indent=1), encoding="utf-8")
print(dst, [c["stats"]["expansions"] for c in cases], [c["stats"]["gender"] for c in cases])
