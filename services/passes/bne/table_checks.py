# source: archAIc printed-docs pipeline, runners/bne/table_checks.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""23 Nov (Vicent): 'every cell must contain its text' -- count, per shard dir, the text words (Strings with a letter or digit) of table cells
whose box is not inside their cell polygon (TOL_PX tolerance), split into 'interlocking' (the word box overlaps a word box of another cell:
two rows whose print interlocks, no single border can hold both; the border is at the upper row's bottom) and the rest. Dots / rule
fragments crossing a border are counted apart. Library: words_outside(dir) -> dict; CLI: table_checks.py <dir>."""
import sys, glob, json
import numpy as np, cv2
from lxml import etree as ET
TOL_PX = 3.0


def page_counts(f):
    root = ET.parse(f).getroot(); ns = root.tag.split('}')[0] + '}'; cells = []
    for b in root.iter(ns + 'TextBlock'):
        if b.get('TYPE') != 'table_cell': continue
        pg = b.find(f'{ns}Shape/{ns}Polygon')
        if pg is None: continue
        poly = np.array([[float(v) for v in p.split(',')] for p in pg.get('POINTS').split()], np.float32).reshape(-1, 1, 2)
        ws = []
        for s in b.iter(ns + 'String'):
            t = (s.get('CONTENT') or '').strip()
            if not t or t in ('|', '¦', '│') or s.get('HPOS') is None: continue
            x, y, w, h = (float(s.get(a)) for a in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')); ws.append((x, y, x + w, y + h, any(ch.isalnum() for ch in t)))
        cells.append((poly, ws))
    allw = [(i, w) for i, (_, ws) in enumerate(cells) for w in ws if w[4]]
    out = dict(text_outside=0, interlocking=0, nontext_crossing=0, text_words=len(allw))
    for i, (poly, ws) in enumerate(cells):
        for w in ws:
            if all(cv2.pointPolygonTest(poly, (q[0], q[1]), True) >= -TOL_PX for q in ((w[0], w[1]), (w[2], w[1]), (w[2], w[3]), (w[0], w[3]))): continue
            if not w[4]: out['nontext_crossing'] += 1; continue
            out['text_outside'] += 1
            if any(j != i and min(w[2], v[2]) - max(w[0], v[0]) > 1 and min(w[3], v[3]) - max(w[1], v[1]) > 1 for j, v in allw): out['interlocking'] += 1
    return out


def words_outside(d, pages=None):
    tot = dict(text_outside=0, interlocking=0, nontext_crossing=0, text_words=0)
    for f in sorted(glob.glob(f'{d}/*.alto.xml')):
        if pages is not None and f.split('/')[-1][:-9] not in pages: continue
        for k, v in page_counts(f).items(): tot[k] += v
    tot['avoidable'] = tot['text_outside'] - tot['interlocking']
    return tot


if __name__ == '__main__': print(json.dumps(words_outside(sys.argv[1])))
