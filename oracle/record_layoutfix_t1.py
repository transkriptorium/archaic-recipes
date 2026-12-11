#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow", "lxml", "numpy", "shapely"]
# ///
"""Tier-1 layout_fix oracle, no services: Python fix_page_file with layout=None on every fixture's merged ALTO.
  uv run oracle/record_layoutfix_t1.py [--src services/passes/bne] [--out fixtures/bne]
writes oracle/<pid>.layoutfix_t1.alto.xml and oracle/<pid>.layoutfix_t1.stats.json ({stats, halves}); --parts-dir DIR also dumps every part there."""
import argparse, json, os, shutil, sys, tempfile
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from layoutfix_oracle import run_parts, load_image

ap = argparse.ArgumentParser()
ap.add_argument('--src', default='services/passes/bne'); ap.add_argument('--out', default='fixtures/bne'); ap.add_argument('--parts-dir')
a = ap.parse_args()
sys.path.insert(0, a.src)
import layout_fix as LF
for c in json.load(open(f'{a.out}/selection.json')):
    pid = f"{c['theme']}__{c['issue_uuid']}__p{c['page']:04d}"
    src_alto = f'{a.out}/oracle/{pid}.merged.alto.xml'; image = load_image(f'{a.out}/pages/{pid}.jpg')
    final, stats, halves, dumps = run_parts(a.src, src_alto, image)
    tmp = tempfile.mkdtemp(); p = f'{tmp}/x.alto.xml'; shutil.copy(src_alto, p)   # the real entry point must agree with the part-by-part run
    st2, h2 = LF.fix_page_file(p, image, layout=None, P=LF.params())
    assert open(p, 'rb').read() == final and st2 == stats and h2 == halves, pid
    shutil.rmtree(tmp)
    open(f'{a.out}/oracle/{pid}.layoutfix_t1.alto.xml', 'wb').write(final)
    json.dump(dict(stats=stats, halves=halves), open(f'{a.out}/oracle/{pid}.layoutfix_t1.stats.json', 'w'), indent=1)
    if a.parts_dir:
        os.makedirs(a.parts_dir, exist_ok=True)
        for k, v in dumps.items(): open(f'{a.parts_dir}/{pid}.{k}.alto.xml', 'wb').write(v)
    print(pid, stats)
