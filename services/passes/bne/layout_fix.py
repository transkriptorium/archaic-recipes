# source: archAIc printed-docs pipeline, runners/bne/layout_fix.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""Page-layout fixes as worker capabilities (17 Nov, Vicent). Python prototype; each capability is an explicit function with parameters that edits
an ALTO tree in place and returns counters (to be ported to Rust in the archAIc server).

Definitions (alto_layout.merge): a PERO line that no PP-DocLayout box overlaps stays in PERO's catch-all TextBlock with no TYPE = an ORPHAN line.

split_gutter_lines(root, W, H, P) -> (counters, halves)
  A TextLine crosses a column gutter when an edge (left or right) of a typed text block that overlaps the line vertically (>= 30% of its height)
  lies strictly inside the line (more than P.min_side_frac of the line width from either end) AND the page shows a gutter there: at least
  P.col_evidence other lines END there (left column) AND at least P.col_evidence other lines START there (right column), within 1.5 line heights (so true full-width lines are never split). Split x = the widest
  gap: with the page image, the column of least ink within +-P.edge_win x line height of the edge (else the widest gap between word boxes there,
  else the edge itself). The line becomes two TextLines (IDs <id>_a / <id>_b): polygon clipped at x, box recomputed, PERO words partitioned by word centre
  (PERO text = the pero ALTERNATIVEs of each String, else its CONTENT). Each half goes to the block containing it (else stays orphan). The halves
  are returned for a Qwen re-read (reread_halves) with the production line read (qwen_lines.py: same prompt, folds, guards).
fix_orphans(root, W, H, P, image=None, layout=None) -> counters
  Orphan lines are clustered in document order: consecutive lines join while the vertical gap < P.cluster_gap x line height and their
  x-overlap >= P.cluster_xov (of the narrower). Per cluster:
  TIER 2 (if image and layout are given): crop the cluster box + P.t2_margin x its height (and >= P.t2_min_px) on every side, run PP-DocLayout
    (layout(image_crop) -> regions), map boxes back; a non-illustration box covering >= P.t2_cover of the cluster box's area gives the label
    -> new block of that label (provenance t2:<label>).
  TIER 1 (else): EXTEND the nearest typed block above only if ALL hold: TYPE in P.extend_types; same column (x-overlap >= P.ext_xov of the
    narrower); vertical gap < P.ext_gap x the cluster's line height; similar text height (ratio within P.ext_hratio); nothing between (no other
    block / illustration intersecting the band between them); the cluster's first line is not title-like (short: < P.title_frac of the block
    width, or mostly upper case). Otherwise a NEW synthetic TextBlock: TYPE "number" for a short top/bottom-band cluster (<= 2 lines, within
    P.num_band_frac (12%) of the page height) that reads like a page/issue number (Pág 88, Núm 58, digits), TYPE "header" for any other short top-band
    cluster, else TYPE "text". When unsure, a new block (never a merge).
  Provenance: Tags/OtherTag ID="SYN_<rule>" TYPE="layout_fix" LABEL="<rule>"; new blocks get ID "block_syn<n>" and TAGREFS="SYN_<rule>";
  lines moved into an extended block get TAGREFS="SYN_t1_extend".
Counters: orphan_lines, clusters, extended, synthetic_text, synthetic_header, synthetic_number, tier2_resolved (by label), gutter_lines_split."""
import re, copy, math, collections
from types import SimpleNamespace
from lxml import etree as ET
from shapely.geometry import Polygon, box as sbox

qn = lambda e: e.tag.split('}')[-1]
ILLU = {'image', 'chart', 'figure'}
DEFAULTS = dict(content_type='reference_content', t2_label_map={'content': 'text'}, col_evidence=3, min_side_frac=0.2, min_side_px=0, gap_h=1.2, edge_win=2.0, cluster_gap=1.5, cluster_xov=0.3, t2_margin=1.0, t2_min_px=40, t2_cover=0.5,
                extend_types=('text',), ext_xov=0.7, ext_gap=1.5, ext_hratio=(0.75, 1.33), title_frac=0.5, band_frac=0.08, num_band_frac=0.12)
NUMRX = re.compile(r'^\s*([-—–]?\s*\d{1,4}\s*[-—–]?|p[áàa]g(ina)?\.?[\s\-—–.]*\d+|n[úùu]m(ero)?\.?[\s\-—–.]*\d+|n\.?\s*[º°o]\.?\s*\d+)\s*[.,]?\s*$', re.I)


def params(**kw): return SimpleNamespace(**{**DEFAULTS, **kw})


def _ns(root): return root.tag[1:].split('}')[0] if root.tag.startswith('{') else ''


def _box(e): return [float(e.get(k) or 0) for k in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')]


def _xyxy(e):
    x, y, w, h = _box(e); return (x, y, x + w, y + h)


def _poly(tl):
    pe = next((p for p in tl.iter() if qn(p) == 'Polygon'), None)
    if pe is not None:
        try:
            p = Polygon([tuple(map(float, s.split(','))) for s in pe.get('POINTS').split()]); return p if p.is_valid else p.buffer(0)
        except Exception: pass
    return sbox(*_xyxy(tl))


def _xov(a, b):
    o = min(a[2], b[2]) - max(a[0], b[0]); return max(0.0, o)


def _text(tl): return ' '.join(s.get('CONTENT', '') for s in tl if qn(s) == 'String')


def _blocks(root):
    ps = next(e for e in root.iter() if qn(e) == 'PrintSpace')
    typed = [b for b in ps if qn(b) == 'TextBlock' and b.get('TYPE') and b.get('TYPE') != 'stamp']
    illus = [b for b in ps if qn(b) == 'Illustration']
    orph_blocks = [b for b in ps if qn(b) == 'TextBlock' and not b.get('TYPE')]
    return ps, typed, illus, orph_blocks


def _refit(el):
    """recompute a TextLine/TextBlock box from its children (Strings / TextLines)"""
    kids = [c for c in el if qn(c) in ('String', 'TextLine')]
    if not kids: return
    xs = [_xyxy(c) for c in kids]
    x0, y0, x1, y1 = min(a[0] for a in xs), min(a[1] for a in xs), max(a[2] for a in xs), max(a[3] for a in xs)
    for k, v in zip(('HPOS', 'VPOS', 'WIDTH', 'HEIGHT'), (x0, y0, x1 - x0, y1 - y0)): el.set(k, str(int(round(v))))


def _tag(root, rule, ns):
    q = lambda t: f'{{{ns}}}{t}' if ns else t
    tags = next((e for e in root if qn(e) == 'Tags'), None)
    if tags is None:
        tags = ET.Element(q('Tags')); kids = list(root); i = next((k for k, e in enumerate(kids) if qn(e) == 'Layout'), len(kids)); root.insert(i, tags)
    tid = f'SYN_{rule}'
    if not any(e.get('ID') == tid for e in tags):
        t = ET.SubElement(tags, q('OtherTag')); t.set('ID', tid); t.set('TYPE', 'layout_fix'); t.set('LABEL', rule)
        t.set('DESCRIPTION', 'synthetic layout (layout_fix.py): ' + rule)
    return tid


# ---------------------------------------------------------------- gutter-crossing lines
def _ink_gap(image, lb, ex, win):
    import numpy as np
    x0 = int(max(lb[0], ex - win)); x1 = int(min(lb[2], ex + win)); y0, y1 = int(lb[1]), int(lb[3])
    if x1 - x0 < 5 or y1 - y0 < 3: return ex
    g = np.asarray(image.crop((x0, y0, x1, y1)).convert('L'), dtype=float)
    thr = min(200.0, float(np.percentile(g, 90)) - 40.0); ink = (g < thr).sum(axis=0).astype(float)
    k = np.ones(5) / 5; sm = np.convolve(ink, k, mode='same')
    m = sm.min(); cand = np.nonzero(sm <= m + 1e-9)[0]   # widest flat minimum: its centre, nearest the edge on ties
    runs = np.split(cand, np.nonzero(np.diff(cand) > 1)[0] + 1)
    best = max(runs, key=lambda r: (len(r), -abs(x0 + r.mean() - ex)))
    return x0 + float(best.mean())

def _words(tl):
    """PERO words of a line with boxes: per String its pero ALTERNATIVEs (box split by characters), else its CONTENT"""
    out = []
    for s in tl:
        if qn(s) != 'String': continue
        x, y, w, h = _box(s); alts = [a for a in s if qn(a) == 'ALTERNATIVE' and (a.get('PURPOSE') or '').startswith('pero')]
        texts = [a.text for a in alts if a.text] if alts else [s.get('CONTENT', '')]
        wc = next((float(m.group(1)) for a in alts for m in [re.search(r'WC=([\d.]+)', a.get('PURPOSE') or '')] if m), float(s.get('WC') or 0)) if alts else float(s.get('WC') or 0)
        n = sum(len(t) for t in texts) + max(0, len(texts) - 1); cur = x
        for t in texts:
            ww = w * len(t) / max(1, n); out.append(dict(text=t, x=cur, y=y, w=ww, h=h, wc=wc)); cur += ww + w / max(1, n)
    return out


def split_gutter_lines(root, W, H, P=None, image=None):
    P = P or params(); ns = _ns(root); q = lambda t: f'{{{ns}}}{t}' if ns else t
    ps, typed, illus, orph_blocks = _blocks(root)
    st = collections.Counter(); halves = []
    tb_boxes = [(b, _xyxy(b)) for b in typed]
    all_lines = [l for b in ps if qn(b) == 'TextBlock' for l in b if qn(l) == 'TextLine']
    for blk in list(ps):
        if qn(blk) != 'TextBlock' or blk.get('TYPE') in ('stamp', 'table'): continue
        for tl in [l for l in blk if qn(l) == 'TextLine']:
            lb = _xyxy(tl); lw = lb[2] - lb[0]; lh = max(1.0, lb[3] - lb[1]); cy = (lb[1] + lb[3]) / 2
            if lw < 4 * lh: continue
            # candidate column edges: an edge of a typed text block (vertically overlapping the line) strictly inside the line's span
            edges = []
            for b_, bb in tb_boxes:
                if b_.get('TYPE') in ('table',) or min(lb[3], bb[3]) - max(lb[1], bb[1]) < 0.3 * lh: continue
                for e_, left_side in ((bb[0], False), (bb[2], True)):
                    if lb[0] + P.min_side_frac * lw < e_ < lb[2] - P.min_side_frac * lw:
                        edges.append((e_, b_ if left_side else None, None if left_side else b_))
            if not edges: continue
            # column evidence: other lines on the page end (left column) or start (right column) at that edge
            def evidence(e_):   # a real gutter: lines END near e_ (left column) AND lines START near e_ (right column)
                ends = starts = 0
                for o in all_lines:
                    if o is tl: continue
                    ob = _xyxy(o)
                    ends += abs(ob[2] - e_) < 1.5 * lh and ob[0] < e_ - 3 * lh
                    starts += abs(ob[0] - e_) < 1.5 * lh and ob[2] > e_ + 3 * lh
                return min(ends, starts)
            edges = [e for e in edges if evidence(e[0]) >= P.col_evidence]
            if not edges: continue
            edges.sort(key=lambda e: abs(e[0] - (lb[0] + lb[2]) / 2))
            ex, left_b, right_b = edges[0]
            ws = _words(tl)
            if len(ws) < 2: continue
            gaps = [((ws[i]['x'] + ws[i]['w'] + ws[i + 1]['x']) / 2, ws[i + 1]['x'] - (ws[i]['x'] + ws[i]['w'])) for i in range(len(ws) - 1)]
            near = [g for g in gaps if abs(g[0] - ex) <= P.edge_win * lh]
            if image is not None:   # the ink gap in the image: column of least ink within +-P.edge_win x lh of the edge (5-px smoothed)
                x = _ink_gap(image, lb, ex, P.edge_win * lh)
            else: x = max(near, key=lambda g: g[1])[0] if near else ex
            L = [w for w in ws if w['x'] + w['w'] / 2 < x]; R = [w for w in ws if w['x'] + w['w'] / 2 >= x]
            if not L or not R: continue
            poly = _poly(tl); new = []
            for tag_, part, clip in (('a', L, sbox(lb[0] - 5, lb[1] - 5, x, lb[3] + 5)), ('b', R, sbox(x, lb[1] - 5, lb[2] + 5, lb[3] + 5))):
                nl = ET.Element(q('TextLine')); nl.set('ID', f"{tl.get('ID')}_{tag_}")
                if tl.get('BASELINE'): nl.set('BASELINE', tl.get('BASELINE'))
                pp = poly.intersection(clip)
                if pp.is_empty: pp = clip
                if pp.geom_type != 'Polygon': pp = max(getattr(pp, 'geoms', [pp]), key=lambda g: g.area).convex_hull if hasattr(pp, 'geoms') else pp.envelope
                sh = ET.SubElement(nl, q('Shape')); pg = ET.SubElement(sh, q('Polygon'))
                pg.set('POINTS', ' '.join(f'{int(round(a))},{int(round(b))}' for a, b in list(pp.exterior.coords)[:-1]))
                for w in part:
                    s = ET.SubElement(nl, q('String')); s.set('CONTENT', w['text'])
                    for k, v in zip(('HPOS', 'VPOS', 'WIDTH', 'HEIGHT'), (w['x'], w['y'], w['w'], w['h'])): s.set(k, str(int(round(v))))
                    s.set('WC', f"{w['wc']:.4f}")
                _refit(nl); new.append(nl)
            # place halves: each into the block whose box contains its centre (left/right edge blocks first), else the original block
            idx = list(blk).index(tl); blk.remove(tl)
            for nl, tgt in zip(new, (left_b, right_b)):
                nb = _xyxy(nl); c = ((nb[0] + nb[2]) / 2, (nb[1] + nb[3]) / 2)
                cont = [(b, bb) for b, bb in tb_boxes if bb[0] <= c[0] <= bb[2] and bb[1] <= c[1] <= bb[3]]
                tgt = min(cont, key=lambda t: (t[1][2] - t[1][0]) * (t[1][3] - t[1][1]))[0] if cont else None
                if tgt is None or tgt is blk: blk.insert(idx, nl); idx += 1
                else:
                    ys = [(_xyxy(l)[1], k) for k, l in enumerate(tgt) if qn(l) == 'TextLine']
                    pos = next((k for y_, k in ys if y_ > nb[1]), len(list(tgt)))
                    tgt.insert(pos, nl)
                halves.append(nl)
            st['gutter_lines_split'] += 1
    return dict(st), halves


# ---------------------------------------------------------------- orphan lines
def _clusters(lines, P):
    cl = []
    for tl in lines:
        b = _xyxy(tl); h = max(1.0, b[3] - b[1])
        if cl:
            pb = _xyxy(cl[-1][-1]); ph = max(1.0, pb[3] - pb[1]); gap = b[1] - pb[3]
            if -0.5 * min(h, ph) <= gap < P.cluster_gap * max(h, ph) and _xov(b, pb) >= P.cluster_xov * min(b[2] - b[0], pb[2] - pb[0]):
                cl[-1].append(tl); continue
        cl.append([tl])
    return cl


def _cbox(c):
    bs = [_xyxy(l) for l in c]; return (min(b[0] for b in bs), min(b[1] for b in bs), max(b[2] for b in bs), max(b[3] for b in bs))


def _lh(lines): return sorted(max(1.0, _xyxy(l)[3] - _xyxy(l)[1]) for l in lines)[len(lines) // 2]


def _titleish(tl, ref_w, P):
    t = _text(tl); b = _xyxy(tl); letters = [c for c in t if c.isalpha()]
    upper = len(letters) >= 3 and sum(c.isupper() for c in letters) / len(letters) > 0.7
    return (b[2] - b[0]) < P.title_frac * ref_w or upper


def fix_orphans(root, W, H, P=None, image=None, layout=None):
    P = P or params(); ns = _ns(root); q = lambda t: f'{{{ns}}}{t}' if ns else t
    ps, typed, illus, orph_blocks = _blocks(root)
    st = collections.Counter(); t2lab = collections.Counter()
    lines = [l for b in orph_blocks for l in b if qn(l) == 'TextLine']
    st['orphan_lines'] = len(lines)
    if not lines: return dict(st)
    clusters = _clusters(lines, P); st['clusters'] = len(clusters)
    obstacles = [(b, _xyxy(b)) for b in typed] + [(i, _xyxy(i)) for i in illus]
    nsyn = 0
    for c in clusters:
        cb = _cbox(c); lh = _lh(c); rule = None; label = None
        # ---- tier 2: PP-DocLayout on the crop
        if image is not None and layout is not None:
            m = max(P.t2_min_px, P.t2_margin * (cb[3] - cb[1]))
            x0, y0, x1, y1 = max(0, cb[0] - m), max(0, cb[1] - m), min(W, cb[2] + m), min(H, cb[3] + m)
            try: regs = layout(image.crop((int(x0), int(y0), int(x1), int(y1))))
            except Exception: regs = []; st['tier2_errors'] += 1
            ca = max(1.0, (cb[2] - cb[0]) * (cb[3] - cb[1])); best = None
            for r in regs:
                if r['label'] in ILLU: continue
                rx0, ry0, rx1, ry1 = r['bbox']; rb = (rx0 + x0, ry0 + y0, rx1 + x0, ry1 + y0)
                inter = _xov(cb, rb) * max(0.0, min(cb[3], rb[3]) - max(cb[1], rb[1]))
                if inter / ca >= P.t2_cover and (best is None or inter > best[0]): best = (inter, r['label'], r.get('score', 0))
            if best:   # rule keeps PP-DocLayout's label; TYPE maps it (Vicent 18 Nov: content -> text, it fires on table-column crops)
                src = 'stamp' if best[1] == 'seal' else best[1]; label = P.t2_label_map.get(src, src); rule = f't2_{src}'; t2lab[src] += 1; st['tier2_resolved'] += 1
        # ---- tier 1: extend the block above, or a new synthetic block
        if rule is None:
            above = [(b, bb) for b, bb in obstacles if qn(b) == 'TextBlock' and bb[3] <= cb[1] + 0.5 * lh and _xov(cb, bb) > 0]
            above.sort(key=lambda t: cb[1] - t[1][3])
            ext = None
            if above:
                b, bb = above[0]; blines = [l for l in b if qn(l) == 'TextLine']
                ok = (b.get('TYPE') in P.extend_types and blines
                      and _xov(cb, bb) >= P.ext_xov * min(cb[2] - cb[0], bb[2] - bb[0])
                      and (cb[1] - bb[3]) < P.ext_gap * lh
                      and P.ext_hratio[0] <= lh / _lh(blines) <= P.ext_hratio[1]
                      and not _titleish(c[0], bb[2] - bb[0], P))
                if ok:   # nothing between: no other block/illustration intersecting the band between the block's bottom and the cluster's top
                    band = (max(cb[0], bb[0]), bb[3], min(cb[2], bb[2]), cb[1])
                    if band[3] > band[1]:
                        ok = not any(o is not b and _xov(band, ob) > 0 and min(band[3], ob[3]) > max(band[1], ob[1]) for o, ob in obstacles)
                if ok: ext = b
            if ext is not None:
                tid = _tag(root, 't1_extend', ns)
                for l in c:
                    l.getparent().remove(l); l.set('TAGREFS', (l.get('TAGREFS', '') + ' ' + tid).strip()); ext.append(l)
                _refit(ext); st['extended'] += 1; st['extended_lines'] += len(c)
                continue
            top = cb[1] < P.band_frac * H; bottom = cb[3] > (1 - P.band_frac) * H; short = len(c) <= 2
            ntop = cb[1] < P.num_band_frac * H; nbot = cb[3] > (1 - P.num_band_frac) * H   # 18 Nov: number band 12% (patterns unchanged)
            if short and (ntop or nbot) and all(NUMRX.match(_text(l)) for l in c): label, rule = 'number', 't1_number'
            elif short and top: label, rule = 'header', 't1_header'
            else: label, rule = 'text', 't1_new'
        tid = _tag(root, rule, ns)
        nb = ET.Element(q('TextBlock')); nb.set('ID', f'block_syn{nsyn}'); nsyn += 1; nb.set('TYPE', label); nb.set('TAGREFS', tid)
        sh = ET.SubElement(nb, q('Shape')); pg = ET.SubElement(sh, q('Polygon'))
        pg.set('POINTS', f'{int(cb[0])},{int(cb[1])} {int(cb[2])},{int(cb[1])} {int(cb[2])},{int(cb[3])} {int(cb[0])},{int(cb[3])}')
        first_parent = c[0].getparent(); pos = list(ps).index(first_parent)
        for l in c: l.getparent().remove(l); nb.append(l)
        _refit(nb); ps.insert(pos, nb)
        st[f'synthetic_{label}' if rule.startswith('t1') else 'tier2_blocks'] += 1; st['synthetic_lines'] += len(c)
    for b in orph_blocks:   # catch-all blocks emptied by the fix are removed
        if not any(qn(l) == 'TextLine' for l in b) and b.getparent() is not None: b.getparent().remove(b)
    out = dict(st)
    if t2lab: out['tier2_labels'] = dict(t2lab)
    return out


def layout_client(url='http://127.0.0.1:8501/page', timeout=120):
    """PP-DocLayout service client: image (PIL) -> regions [{label, score, bbox}]"""
    import io, json, urllib.request
    def call(im):
        b = io.BytesIO(); im.save(b, 'JPEG', quality=92)
        req = urllib.request.Request(url, data=b.getvalue(), headers={'Content-Type': 'application/octet-stream', 'X-Page-Id': 'layout_fix'})
        return json.load(urllib.request.urlopen(req, timeout=timeout))['regions']
    return call


def relabel_content(root, P=None):
    """Vicent 18 Nov: an ORIGINAL PP-DocLayout block TYPE="content" (from the layout merge; not a layout_fix synthetic block) becomes
    TYPE="reference_content" (the live table-of-contents name). Its LayoutTag/TAGREFS keep PP-DocLayout's own class. -> counters"""
    P = P or params(); st = collections.Counter()
    for b in root.iter():
        if qn(b) == 'TextBlock' and b.get('TYPE') == 'content' and not (b.get('TAGREFS') or '').startswith('SYN_'):
            b.set('TYPE', P.content_type); st['content_relabelled'] += 1; st['content_relabelled_lines'] += sum(1 for l in b if qn(l) == 'TextLine')
    return dict(st)


def fix_page_file(path, image, layout=None, P=None):
    """the per-page capability as used by the drivers: split gutter lines (ink gap from the image), then fix orphans (tier 2 with `layout`, else
    tier 1). Parses, edits, writes only on success. Returns counters (+ 'halves': ids of the split halves, to be read/re-read by Qwen)."""
    P = P or params(); tree = ET.parse(path); root = tree.getroot()
    pg = next(e for e in root.iter() if qn(e) == 'Page'); W, H = float(pg.get('WIDTH')), float(pg.get('HEIGHT'))
    rc = relabel_content(root, P)   # before the orphan fix: tier-2 'content' stays -> 'text' (t2_label_map)
    s, halves = split_gutter_lines(root, W, H, P, image=image); o = fix_orphans(root, W, H, P, image=image, layout=layout)
    import layout_cleanup as _LC   # 23 Nov (Vicent): facing-page strips -> neighbour_page, fragmented synthetic lists merged
    cl = _LC.cleanup(root, W, H, image=image) if getattr(P, 'cleanup', True) else {}
    tree.write(path, encoding='utf-8', xml_declaration=True)
    out = collections.Counter({k: v for k, v in list(s.items()) + list(o.items()) + list(rc.items()) + list(cl.items()) if isinstance(v, int)})
    out['content_relabelled'] += 0
    for k, v in o.get('tier2_labels', {}).items(): out[f'tier2_label:{k}'] += v
    out['pages'] += 1; out['pages_with_orphans'] += o.get('orphan_lines', 0) > 0
    return dict(out), [h.get('ID') for h in halves]
