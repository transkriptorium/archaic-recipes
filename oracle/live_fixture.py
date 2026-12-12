#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==13.0.0", "lxml"]
# ///
"""Builds fixtures/bne/live/ from one page of a live run (the table pass of the production stack, OpenCV 5.0.0.93).

  uv run oracle/live_fixture.py <pid> <page.jpg> <tables_input.alto.xml> <tables_output.alto.xml> <model_calls.json>

Writes <pid>.jpg, <pid>.input.alto.xml, <pid>.output.alto.xml (the ALTO the live pass shipped), <pid>.prior.json (the Qwen column-prior
reply and its prompt token count, taken from the recorded model calls) and <pid>.tables.png: the page as Pillow decodes it with everything
outside the table frames blacked out (the pass only reads those crops), so a test can feed the Rust pass Pillow's pixels.
"""
import json, pathlib, shutil, sys
from lxml import etree as ET
from PIL import Image

NS = "http://www.loc.gov/standards/alto/ns-v4#"
pid, jpg, inp, out, calls = sys.argv[1:6]
dst = pathlib.Path(__file__).resolve().parent.parent / "fixtures/bne/live"
dst.mkdir(exist_ok=True)
shutil.copy(jpg, dst / f"{pid}.jpg")
shutil.copy(inp, dst / f"{pid}.input.alto.xml")
shutil.copy(out, dst / f"{pid}.output.alto.xml")
priors = [(c["response"]["choices"][0]["message"]["content"], c["response"]["usage"]["prompt_tokens"])
          for c in json.load(open(calls)) if "columns" in c["response"]["choices"][0]["message"]["content"]]
assert len(priors) == 1, priors
(dst / f"{pid}.prior.json").write_text(json.dumps({"text": priors[0][0], "prompt_tokens": priors[0][1]}))
root = ET.parse(inp).getroot(); im = Image.open(jpg).convert("RGB"); canvas = Image.new("RGB", im.size)
for b in root.iter("{%s}TextBlock" % NS):
    if b.get("TYPE") == "table" and len(b.findall("{%s}TextLine" % NS)) >= 20:
        x, y, w, h = (int(float(b.get(a))) for a in ("HPOS", "VPOS", "WIDTH", "HEIGHT"))
        canvas.paste(im.crop((x, y, x + w, y + h)), (x, y))
canvas.save(dst / f"{pid}.tables.png", optimize=True)
print({p.name: p.stat().st_size for p in sorted(dst.iterdir())})
