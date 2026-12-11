# source: archAIc printed-docs pipeline, runners/bne/zones.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""21 Nov TEST (Vicent): separator zones on a page. venv: pero (cv2). Long printed rules (horizontal / vertical) partition the page into zones;
every TextBlock / Illustration gets the zone holding most of its box. All thresholds are the PARAMS below (hand-set, none tuned on the test pages).
Writes <out>/zones.json {page: {rules, zones, block_zone, ill_zone}}, renders, and a zoned ALTO copy per page: rules as GraphicalElement
(TAGREFS SEPARATOR -> OtherTag TYPE="separator"), each TextBlock / Illustration TAGREFS ZONE_<n> -> OtherTag ID ZONE_<n> TYPE="zone".
Usage: zones.py <pages_dir with <key>.jpg + <key>.alto.xml> <out_dir>"""
import sys, os, glob, json
import numpy as np, cv2
from lxml import etree as ET
from PIL import Image, ImageDraw
Image.MAX_IMAGE_PIXELS = None
PARAMS = dict(BIN_BLOCK=31, BIN_C=10,          # adaptive threshold (CHANGED from 15 after case 1: faint double rules)
              H_MIN_FRAC=0.06,                 # a horizontal rule piece spans >= 6% of the page width (pieces are merged; CHANGED from 0.12 after case 1)
              V_MIN_FRAC=0.08,                 # a vertical rule spans >= 8% of the page height
              MAX_THICK_FRAC=0.006,            # rule thickness <= 0.6% of the shorter page side (bold display type is thicker)
              SCALE=0.25,                      # zone map resolution
              RULE_DILATE=2,                   # zone-map pixels a rule blocks on each side
              MIN_ZONE_FRAC=0.004,             # zones smaller than 0.4% of the page are absorbed by their largest neighbour
              MERGE_GAP_FRAC=0.25,             # collinear rule pieces with a gap < 25% of the page side are one rule
              EDGE_GAP_FRAC=0.2,               # a rule ending within 20% of the page side from the edge is extended to the edge (margins are open)
              SNAP_FRAC=0.06)                  # a vertical rule ending within 6% of the page height of a horizontal rule is extended to it             # zones smaller than 0.4% of the page are absorbed by their largest neighbour
P = PARAMS
def rules(img, ills=()):
    g = cv2.cvtColor(img, cv2.COLOR_RGB2GRAY); bw = cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_MEAN_C, cv2.THRESH_BINARY_INV, P['BIN_BLOCK'], P['BIN_C'])
    H, W = bw.shape; th = max(2, P['MAX_THICK_FRAC'] * min(H, W)); out = []
    for kind, k in (('h', (max(10, int(P['H_MIN_FRAC'] * W)), 1)), ('v', (1, max(10, int(P['V_MIN_FRAC'] * H))))):
        m = cv2.morphologyEx(bw, cv2.MORPH_OPEN, cv2.getStructuringElement(cv2.MORPH_RECT, k)); n, lab, st, _ = cv2.connectedComponentsWithStats(m, 8)
        for i in range(1, n):
            x, y, w, h = (int(v) for v in st[i, :4])
            inside = any(b[0] - 5 <= x and b[1] - 5 <= y and x + w <= b[2] + 5 and y + h <= b[3] + 5 for b in ills)   # lines drawn inside a picture are not separators
            if (h if kind == 'h' else w) <= th and not inside: out.append(dict(kind=kind, box=[x, y, x + w, y + h]))
    return close(out, W, H, th), W, H


def close(R, W, H, th):
    """merge collinear pieces, extend rules to the page edge / to the nearest crossing rule so that ruled boxes become closed zones"""
    def merge(rs, kind):
        a, b = (0, 2) if kind == 'h' else (1, 3); c0, c1 = (1, 3) if kind == 'h' else (0, 2); side = W if kind == 'h' else H; out = []
        for r in sorted(rs, key=lambda r: ((r['box'][c0] + r['box'][c1]) / 2, r['box'][a])):
            if out and abs((out[-1]['box'][c0] + out[-1]['box'][c1]) / 2 - (r['box'][c0] + r['box'][c1]) / 2) <= 2 * th and r['box'][a] - out[-1]['box'][b] < P['MERGE_GAP_FRAC'] * side:
                o = out[-1]['box']; o[b] = max(o[b], r['box'][b]); o[c0] = min(o[c0], r['box'][c0]); o[c1] = max(o[c1], r['box'][c1])
            else: out.append(dict(kind=kind, box=list(r['box'])))
        return out
    hs, vs = merge([r for r in R if r['kind'] == 'h'], 'h'), merge([r for r in R if r['kind'] == 'v'], 'v')
    for r in hs:
        b = r['box']
        if b[0] < P['EDGE_GAP_FRAC'] * W: b[0] = 0
        if W - b[2] < P['EDGE_GAP_FRAC'] * W: b[2] = W
    for r in vs:
        b = r['box']; xm = (b[0] + b[2]) / 2
        up = [h['box'][3] for h in hs if h['box'][0] <= xm <= h['box'][2] and h['box'][3] <= b[1] + th and b[1] - h['box'][3] <= P['SNAP_FRAC'] * H]
        dn = [h['box'][1] for h in hs if h['box'][0] <= xm <= h['box'][2] and h['box'][1] >= b[3] - th and h['box'][1] - b[3] <= P['SNAP_FRAC'] * H]
        b[1] = max(up) - 1 if up else (0 if b[1] < P['EDGE_GAP_FRAC'] * H else b[1]); b[3] = min(dn) + 1 if dn else (H if H - b[3] < P['EDGE_GAP_FRAC'] * H else b[3])
    return hs + vs


def zone_map(R, W, H):
    s = P['SCALE']; w, h = max(1, int(W * s)), max(1, int(H * s)); m = np.zeros((h, w), np.uint8); d = P['RULE_DILATE']
    for r in R:
        x0, y0, x1, y1 = (int(v * s) for v in r['box']); cv2.rectangle(m, (max(0, x0 - d), max(0, y0 - d)), (min(w - 1, x1 + d), min(h - 1, y1 + d)), 255, -1)
    n, lab = cv2.connectedComponents((m == 0).astype(np.uint8), connectivity=4)
    sizes = np.bincount(lab.ravel(), minlength=n); minpx = P['MIN_ZONE_FRAC'] * w * h
    for z in range(1, n):   # absorb tiny zones into the largest neighbouring zone
        if 0 < sizes[z] < minpx:
            ys, xs = np.where(lab == z); y0, y1, x0, x1 = max(0, ys.min() - 3 * d), min(h, ys.max() + 3 * d + 1), max(0, xs.min() - 3 * d), min(w, xs.max() + 3 * d + 1)
            nb = [v for v in np.unique(lab[y0:y1, x0:x1]) if v not in (0, z) and sizes[v] >= minpx]
            if nb: lab[lab == z] = max(nb, key=lambda v: sizes[v])
    return lab, s


def zone_of(lab, s, box):
    x0, y0, x1, y1 = (int(v * s) for v in box); sub = lab[max(0, y0):max(y0 + 1, y1), max(0, x0):max(x0 + 1, x1)].ravel(); sub = sub[sub > 0]
    return int(np.bincount(sub).argmax()) if len(sub) else 0


qn = lambda e: e.tag.split('}')[-1]
if __name__ == '__main__':
    D, OUT = sys.argv[1], sys.argv[2]; os.makedirs(f'{OUT}/alto', exist_ok=True); os.makedirs(f'{OUT}/render', exist_ok=True)
    res = {}
    for jp in sorted(glob.glob(f'{D}/*.jpg')):
        key = os.path.basename(jp)[:-4]; img = np.asarray(Image.open(jp).convert('RGB'))
        tree = ET.parse(f'{D}/{key}.alto.xml'); root = tree.getroot(); ns = root.tag.split('}')[0] + '}'
        ib = [[float(e.get('HPOS')), float(e.get('VPOS')), float(e.get('HPOS')) + float(e.get('WIDTH')), float(e.get('VPOS')) + float(e.get('HEIGHT'))] for e in root.iter(ns + 'Illustration')]
        R, W, H = rules(img, ib); lab, s = zone_map(R, W, H)
        bz, iz = {}, {}
        for e in root.iter(ns + 'TextBlock', ns + 'Illustration'):
            b = [float(e.get('HPOS')), float(e.get('VPOS')), float(e.get('HPOS')) + float(e.get('WIDTH')), float(e.get('VPOS')) + float(e.get('HEIGHT'))]
            z = zone_of(lab, s, b); (iz if qn(e) == 'Illustration' else bz)[e.get('ID')] = z
        zs = sorted({*bz.values(), *iz.values()})
        zbox = {}
        for z in zs:
            ys, xs = np.where(lab == z)
            if len(xs): zbox[z] = [int(xs.min() / s), int(ys.min() / s), int(xs.max() / s), int(ys.max() / s)]
        res[key] = dict(rules=R, zones=zbox, block_zone=bz, ill_zone=iz, n_zones=len(zbox), zones_with_2plus_ills=sum(1 for z in zs if sum(1 for v in iz.values() if v == z) >= 2))
        # zoned ALTO copy (test format)
        tags = root.find(ns + 'Tags')
        if tags is None: tags = ET.Element(ns + 'Tags'); root.insert(list(root).index(root.find(ns + 'Layout')), tags)
        ET.SubElement(tags, ns + 'OtherTag', ID='SEPARATOR', TYPE='separator', LABEL='printed rule')
        for z in zbox: ET.SubElement(tags, ns + 'OtherTag', ID=f'ZONE_{z}', TYPE='zone', LABEL=f'zone {z}')
        ps = next(root.iter(ns + 'PrintSpace'))
        for n_, r in enumerate(R):
            x0, y0, x1, y1 = r['box']; ET.SubElement(ps, ns + 'GraphicalElement', ID=f'sep_{n_}', HPOS=str(x0), VPOS=str(y0), WIDTH=str(x1 - x0), HEIGHT=str(y1 - y0), TAGREFS='SEPARATOR')
        for e in root.iter(ns + 'TextBlock', ns + 'Illustration'):
            z = (iz if qn(e) == 'Illustration' else bz).get(e.get('ID'))
            if z: e.set('TAGREFS', ((e.get('TAGREFS') or '') + f' ZONE_{z}').strip())
        tree.write(f'{OUT}/alto/{key}.alto.xml', encoding='utf-8', xml_declaration=True)
        im = Image.open(jp).convert('RGB'); dr = ImageDraw.Draw(im); pal = [(230, 25, 75), (60, 180, 75), (0, 130, 200), (245, 130, 48), (145, 30, 180), (70, 240, 240), (240, 50, 230), (128, 128, 0)]
        for r in R: dr.rectangle(r['box'], outline=(255, 0, 0), width=4)
        for z, b in zbox.items(): dr.rectangle(b, outline=pal[z % len(pal)], width=8); dr.text((b[0] + 10, b[1] + 10), f'Z{z}', fill=pal[z % len(pal)])
        for e in root.iter(ns + 'Illustration'):
            b = [int(float(e.get('HPOS'))), int(float(e.get('VPOS'))), int(float(e.get('HPOS')) + float(e.get('WIDTH'))), int(float(e.get('VPOS')) + float(e.get('HEIGHT')))]
            z = iz.get(e.get('ID'), 0); dr.rectangle(b, outline=pal[z % len(pal)], width=14)
        im.thumbnail((1600, 1600)); im.save(f'{OUT}/render/{key}.jpg', quality=85)
        print(key[-40:], 'rules', len(R), 'zones', len(zbox), 'ills', len(iz), 'zones>=2ills', res[key]['zones_with_2plus_ills'], flush=True)
    json.dump(dict(params=PARAMS, pages=res), open(f'{OUT}/zones.json', 'w'))
