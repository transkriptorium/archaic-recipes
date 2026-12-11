# source: archAIc printed-docs pipeline, runners/bne/table_grid.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""Vicent's table grid (20 Nov): a proper grid from baselines + TATR columns, nothing else. venv: any (pure python).
  row rulers      : our text lines grouped into rows (centres within ROW_TOL x median line height); a row's ruler is the polyline through the
                    BASELINES of its lines, sorted by x, extended flat to the left/right border. Row r = the band between ruler r-1 (or the top
                    border) and ruler r; the band below the last ruler joins the last row.
  column separators: between adjacent TATR columns (x-sorted, NMS as table_tsr_common): the midline of their gap or overlap; straight vertical.
  border          : BORDER='crop' -> the crop frame (BNE: the PP-DocLayout table block itself); BORDER='tatr' -> TATR's table box (falls back to the crop).
  cells           : polygons between consecutive rulers and separators; bbox = polygon bbox (for GriTS). Words go to the column holding most of their
                    width and to their line's row; a word crossing a separator is counted and NOT cut: the cell crop is widened to cover its words.
  TATR spanning cells inside TATR's column-header box that cover >= 2 columns become header spans.
Usage: table_grid.py <dataset_dir> <tatr_run.json> <out.json> [PARAM=value ...]"""
import sys, os, re, json, collections
PARAMS = dict(ROW_TOL=0.5, BORDER='crop', TATR_SCORE=0.5, NMS_IOU=0.5, BODY_SPANS=1, BRACE_H_FRAC=1.8, GROUP_GAP_FRAC=1.5, MIN_GROUPS=3,
              PRUNE=1, SPLIT_FRAC=0.5, WORD_GAP_FRAC=0.6, MIN_CROSS_ROWS=2, MIN_WHITE=0.9, CONTENT_MIN_ROWS=2, CONTENT_MIN_FRAC=0.0, QFIT=0, SNAP_FRAC=0.03, RULE_W=1.0,
              CONT_MERGE=1, CONT_INDENT_FRAC=0.5, KEY_NUM_FRAC=0.6, HDR_MAX_FRAC=0.25)   # 22 Nov column fix (see refine_columns)   # MIN_GROUPS: hand-set (a table with < 3 multi-row groups is a one-line-per-cell table)   # GROUP_GAP_FRAC: hand-set   # BODY_SPANS/BRACE_H_FRAC: 21 Nov, row groups (hand-set 1.8)   # ROW_TOL as in table_geom (hand-set); NMS as table_tsr_common


def nms(objs, thr):
    def iou(a, b):
        i = max(0, min(a[2], b[2]) - max(a[0], b[0])) * max(0, min(a[3], b[3]) - max(a[1], b[1])); u = (a[2] - a[0]) * (a[3] - a[1]) + (b[2] - b[0]) * (b[3] - b[1]) - i
        return i / u if u > 0 else 0
    keep = []
    for o in sorted(objs, key=lambda o: -o['score']):
        if all(iou(o['box'], k['box']) <= thr for k in keep): keep.append(o)
    return keep


# 22 Nov (Vicent, LAS AGUAS DE ESPAÑA: TATR put ~25 separators through dot leaders). Word classes for the column fix:
LEADER = re.compile(r'^[.·…_\-–—,:;\s]+$'); DITTO = re.compile(r'^([“”"„〃\'`´,]+|id\.?|idem\.?|ídem\.?)$', re.I)
TRAIL = re.compile(r'([.·…_]{2,}[.·…_\s]*)$')


def is_content(t): return bool(t) and not LEADER.match(t) and not DITTO.match(t) and any(ch.isalnum() for ch in t)


def cbox(w):   # content box: a word with trailing leader dots ("Jura......") is shrunk to its letters, by character share
    t = w.get('text') or ''; m = TRAIL.search(t); b = w['box']
    if not m or m.start() == 0: return b
    return [b[0], b[1], b[0] + (b[2] - b[0]) * m.start() / max(1, len(t)), b[3]]


def refine_columns(xs, rows, mh, hdr_y, hint=None, rule=None):
    """Column fix on the separators xs (with the border at both ends). Returns (xs, stats).
    PRUNE (content rules): (2) a separator is dropped when, in > SPLIT_FRAC of the body rows whose content runs cross it (>= MIN_CROSS_ROWS),
    it lies INSIDE a text run (a content word straddles it, or the gap between the content words on both sides is < WORD_GAP_FRAC x median line
    height; leader dots are not content); (1) a column whose body cells hold content in fewer than max(CONTENT_MIN_ROWS, CONTENT_MIN_FRAC x body
    rows) rows (dots, punctuation, dittos, a one-row title only; sparse key columns such as years stay) is merged into its left neighbour (the first column into its right one).
    QFIT (vision count): hint = dict(k, bounds) from Qwen3-VL; keep the k-1 separators best supported by whitespace across the body rows
    (+ RULE_W x printed-rule strength); with fewer than k-1, add Qwen's boundaries snapped (+-SNAP_FRAC x width) to the whitest x."""
    P = PARAMS; st = dict(seps_in=len(xs) - 2)
    body = [r for r in rows if (sum((m['box'][1] + m['box'][3]) / 2 for m in r) / len(r)) > hdr_y] or rows
    runs = [sorted([cbox(w) for l in r for w in (l.get('words') or []) if is_content(w.get('text') or '')], key=lambda b: b[0]) for r in body]
    alpha = [sorted([(cbox(w), any(ch.isalpha() for ch in (w.get('text') or ''))) for l in r for w in (l.get('words') or []) if is_content(w.get('text') or '')], key=lambda t: t[0][0]) for r in body]
    def inside(x, wa):   # (crossed, inside a text run): a content word straddles x, or x falls in a word-sized gap between two WORDS (letters;
        ws = [b for b, _ in wa]   # numbers never count, dense numeric columns sit closer than words)
        if not ws or x <= ws[0][0] or x >= ws[-1][2]: return False, False
        if any(b[0] < x < b[2] for b in ws): return True, True
        L_ = max((t for t in wa if t[0][2] <= x), key=lambda t: t[0][2]); R_ = min((t for t in wa if t[0][0] >= x), key=lambda t: t[0][0])
        return True, L_[1] and R_[1] and (R_[0][0] - L_[0][2]) < P['WORD_GAP_FRAC'] * mh
    def white(x): return sum(1 for ws in runs if not any(b[0] < x < b[2] for b in ws)) / max(1, len(runs))
    seps = xs[1:-1]
    if P['PRUNE']:
        def bad(x):
            c = [inside(x, wa) for wa in alpha]; n = sum(1 for a, _ in c if a); k = sum(1 for _, b in c if b)
            return n >= P['MIN_CROSS_ROWS'] and k > P['SPLIT_FRAC'] * n
        keep = []
        for i, x in enumerate(seps):
            if not bad(x): keep.append(x); continue
            # a separator inside text is MOVED to the whitest x between its neighbours (TATR often puts a real boundary a little off, through the
            # numbers of a dense column); dropped only when no x there is white in >= MIN_WHITE of the body rows
            lo = keep[-1] if keep else xs[0]; hi = seps[i + 1] if i + 1 < len(seps) else xs[-1]
            cand = [v for v in range(int(lo) + 2, int(hi) - 1, 2) if not bad(v)]
            best = max(cand, key=lambda v: (white(v), -abs(v - x))) if cand else None
            if best is not None and white(best) >= P['MIN_WHITE']: keep.append(float(best)); st['moved'] = st.get('moved', 0) + 1
            else: st['dropped_inside_text'] = st.get('dropped_inside_text', 0) + 1
        seps = sorted(set(keep))
        while True:
            e = [xs[0]] + seps + [xs[-1]]; ncol = len(e) - 1
            fill = [sum(1 for ws in runs if any(e[c] <= (b[0] + b[2]) / 2 < e[c + 1] for b in ws)) for c in range(ncol)]
            weak = [c for c in range(ncol) if fill[c] < max(P['CONTENT_MIN_ROWS'], P['CONTENT_MIN_FRAC'] * len(runs))]
            if not weak or ncol <= 1: break
            c = weak[0]
            if os.environ.get('CONT_DEBUG'): print('MERGEDBG', c, fill, [round(v) for v in e], file=sys.stderr)
            seps.pop(c - 1 if c > 0 else 0); st['merged_empty'] = st.get('merged_empty', 0) + 1
    if P['QFIT'] and hint and hint.get('k'):
        k = int(hint['k']); W = xs[-1] - xs[0]
        sc = lambda x: white(x) + P['RULE_W'] * (rule(x) if rule else 0.0)
        if len(seps) > k - 1: seps = sorted(sorted(seps, key=sc, reverse=True)[:max(0, k - 1)])
        for b in sorted(hint.get('bounds') or [], key=lambda b: min([abs(b - s) for s in seps] or [1e9]), reverse=True):
            if len(seps) >= k - 1: break
            if seps and min(abs(b - s) for s in seps) < P['SNAP_FRAC'] * W: continue
            cand = [b + d for d in range(-int(P['SNAP_FRAC'] * W), int(P['SNAP_FRAC'] * W) + 1, 2) if xs[0] < b + d < xs[-1]]
            if cand: seps = sorted(seps + [max(cand, key=lambda x: (sc(x), -abs(x - b)))]); st['added_from_qwen'] = st.get('added_from_qwen', 0) + 1
    st['seps_out'] = len(seps)
    return [xs[0]] + sorted(seps) + [xs[-1]], st


def y_at(poly, x):   # y of a polyline at x (flat beyond the ends)
    if x <= poly[0][0]: return poly[0][1]
    if x >= poly[-1][0]: return poly[-1][1]
    for (x0, y0), (x1, y1) in zip(poly, poly[1:]):
        if x0 <= x <= x1: return y0 + (y1 - y0) * (x - x0) / max(1e-6, x1 - x0)
    return poly[-1][1]


def build(t, dets, W, H, hint=None, rule=None):
    P = PARAMS; L = [l for l in (t.get('lines') or []) if l.get('baseline')]
    if not L: return None, dict(note='no lines')
    D = [d for d in dets if d['score'] >= P['TATR_SCORE']]
    cols = sorted([d['box'] for d in nms([d for d in D if d['label'] == 'table column'], P['NMS_IOU'])], key=lambda b: (b[0] + b[2]) / 2)
    tb = [d['box'] for d in D if d['label'] == 'table']
    bx0, by0, bx1, by1 = (max(0, tb[0][0]), max(0, tb[0][1]), min(W, tb[0][2]), min(H, tb[0][3])) if P['BORDER'] == 'tatr' and tb else (0.0, 0.0, float(W), float(H))
    seps = [((cols[k][2] + cols[k + 1][0]) / 2) for k in range(len(cols) - 1)]
    xs = [bx0] + [s for s in seps if bx0 < s < bx1] + [bx1]
    hs = sorted(l['box'][3] - l['box'][1] for l in L); mh = max(4.0, hs[len(hs) // 2])
    Ls = sorted(L, key=lambda l: (l['box'][1] + l['box'][3]) / 2); rows = []
    for l in Ls:
        y = (l['box'][1] + l['box'][3]) / 2
        if rows and abs(y - sum((m['box'][1] + m['box'][3]) / 2 for m in rows[-1]) / len(rows[-1])) <= P['ROW_TOL'] * mh: rows[-1].append(l)
        else: rows.append([l])
    hb0 = [d['box'] for d in D if d['label'] == 'table column header']
    cfix = None
    if P['PRUNE'] or P['QFIT']: xs, cfix = refine_columns(xs, rows, mh, hb0[0][3] if hb0 else -1, hint, rule)
    rulers = []
    for r in rows:
        pts = sorted(p for l in r for p in l['baseline'])
        rulers.append([[bx0, pts[0][1]]] + pts + [[bx1, pts[-1][1]]])
    tops = [[[bx0, by0], [bx1, by0]]] + rulers[:-1]; bots = rulers[:-1] + [[[bx0, by1], [bx1, by1]]]   # last row extends to the bottom border
    cells = []; info = dict(rows=len(rows), cols=len(xs) - 1, border='crop (PP-DocLayout block)' if P['BORDER'] != 'tatr' or not tb else 'TATR table box', median_line_h=mh)
    for r in range(len(rows)):
        for c in range(len(xs) - 1):
            x0, x1 = xs[c], xs[c + 1]
            up = [[x0, y_at(tops[r], x0)]] + [p for p in tops[r] if x0 < p[0] < x1] + [[x1, y_at(tops[r], x1)]]
            dn = [[x0, y_at(bots[r], x0)]] + [p for p in bots[r] if x0 < p[0] < x1] + [[x1, y_at(bots[r], x1)]]
            poly = up + dn[::-1]; ys = [p[1] for p in poly]
            cells.append(dict(row_nums=[r], column_nums=[c], polygon=[[round(a, 1), round(b, 1)] for a, b in poly], bbox=[x0, min(ys), x1, max(ys)], cell_text='', words=[]))
    # words -> (row of their line, column with most of their width); crossing words counted
    rid = {id(l): i for i, r in enumerate(rows) for l in r}; cross = 0; nw = 0
    for l in L:
        prev_c = None
        for w in sorted(l.get('words') or [], key=lambda w: w['box'][0]):
            nw += 1; bb = cbox(w) if P['PRUNE'] else w['box']; ov = [max(0, min(bb[2], xs[c + 1]) - max(bb[0], xs[c])) for c in range(len(xs) - 1)]
            c = max(range(len(ov)), key=lambda k: ov[k]); cross += sum(1 for v in ov if v > 0) > 1
            if P['PRUNE'] and prev_c is not None and LEADER.match(w.get('text') or '.'): c = prev_c   # (3) leader dots belong to the cell on their left
            prev_c = c
            cells[rid[id(l)] * (len(xs) - 1) + c]['words'].append(dict(w, line_text=l['text']))
    # header spans from TATR
    hb = [d['box'] for d in D if d['label'] == 'table column header']; sp = [d['box'] for d in D if d['label'] == 'table spanning cell']; nsp = 0
    if hb and sp:
        for s in sp:
            if not (s[1] >= hb[0][1] - mh and s[3] <= hb[0][3] + mh): continue
            cs = [c for c in range(len(xs) - 1) if min(s[2], xs[c + 1]) - max(s[0], xs[c]) > 0.5 * (xs[c + 1] - xs[c])]
            rs = [r for r in range(len(rows)) if s[1] - mh / 2 <= (sum((m['box'][1] + m['box'][3]) / 2 for m in rows[r]) / len(rows[r])) <= s[3] + mh / 2]
            if len(cs) < 2 or not rs: continue
            mem = [x for x in cells if x['row_nums'][0] in rs and x['column_nums'][0] in cs and not x.get('merged')]
            if len(mem) != len(rs) * len(cs): continue
            head = mem[0]; head['row_nums'] = sorted(set(rs)); head['column_nums'] = sorted(set(cs))
            head['bbox'] = [min(m['bbox'][0] for m in mem), min(m['bbox'][1] for m in mem), max(m['bbox'][2] for m in mem), max(m['bbox'][3] for m in mem)]
            for m in mem[1:]: head['words'] += m['words']; m['merged'] = True
            nsp += 1
    # 21 Nov (Vicent): row GROUPS in the body. A text block in one column that vertically covers several rows of the other columns becomes ONE cell
    # with row_span = the rows it covers. Evidence (generic, no column names): (a) a brace / tall glyph (word height >= BRACE_H_FRAC x median line
    # height): every column left of it whose cells in the brace's rows hold text is merged over those rows (wrapped names + unit/quantity cells);
    # (b) a TATR spanning cell outside the header covering exactly one column and >= 2 rows. Elsewhere one line = one cell.
    nb = 0
    if P['BODY_SPANS']:
        rc = [sum((m['box'][1] + m['box'][3]) / 2 for m in r) / len(r) for r in rows]; nc = len(xs) - 1
        at = {(x['row_nums'][0], x['column_nums'][0]): x for x in cells if not x.get('merged') and len(x['row_nums']) == 1 and len(x['column_nums']) == 1}
        def merge(c, rr):
            mem = [at.get((r, c)) for r in rr]
            if any(m is None or m.get('merged') for m in mem) or not any(m['words'] for m in mem): return 0
            head = mem[0]; head['row_nums'] = list(rr)
            head['bbox'] = [min(m['bbox'][0] for m in mem), min(m['bbox'][1] for m in mem), max(m['bbox'][2] for m in mem), max(m['bbox'][3] for m in mem)]
            head['polygon'] = [[head['bbox'][0], head['bbox'][1]], [head['bbox'][2], head['bbox'][1]], [head['bbox'][2], head['bbox'][3]], [head['bbox'][0], head['bbox'][3]]]
            for m in mem[1:]: head['words'] += m['words']; m['merged'] = True
            return 1
        hdr_y = hb[0][3] if hb else -1
        for l in L:
            for w in l.get('words') or []:
                if (w['box'][3] - w['box'][1]) < P['BRACE_H_FRAC'] * mh: continue
                rr = [r for r in range(len(rows)) if w['box'][1] <= rc[r] <= w['box'][3] and rc[r] > hdr_y]
                if len(rr) < 2: continue
                for c in range(nc):
                    if xs[c + 1] <= (w['box'][0] + w['box'][2]) / 2 + mh: nb += merge(c, rr)
        # (c) row groups from vertical spacing: consecutive body rows whose centre gap exceeds GROUP_GAP_FRAC x the median gap start a new group;
        #     inside a group of k >= 2 rows, a column filled in fewer rows than the group's densest column is merged into ONE cell over the group
        bodyr = [r for r in range(len(rows)) if rc[r] > hdr_y]
        if len(bodyr) >= 3:
            gaps = sorted(rc[b] - rc[a] for a, b in zip(bodyr, bodyr[1:])); mg = gaps[len(gaps) // 2]
            groups = [[bodyr[0]]]
            for a, b in zip(bodyr, bodyr[1:]):
                if rc[b] - rc[a] > P['GROUP_GAP_FRAC'] * mg: groups.append([b])
                else: groups[-1].append(b)
            for g in (groups if sum(1 for g_ in groups if len(g_) >= 2) >= P['MIN_GROUPS'] else []):
                if len(g) < 2: continue
                fill = {c: sum(1 for r in g if at.get((r, c)) is not None and at[(r, c)]['words'] and not at[(r, c)].get('merged')) for c in range(nc)}
                dense = max(fill.values())
                for c in range(nc):
                    if 0 < fill[c] < dense and fill[c] <= max(1, len(g) // 2): nb += merge(c, g)
            info['row_groups'] = sum(1 for g in groups if len(g) >= 2)
        for s in sp:
            if hb and s[3] <= hb[0][3] + mh: continue
            cs = [c for c in range(nc) if min(s[2], xs[c + 1]) - max(s[0], xs[c]) > 0.5 * (xs[c + 1] - xs[c])]
            rr = [r for r in range(len(rows)) if s[1] <= rc[r] <= s[3]]
            if len(cs) == 1 and len(rr) >= 2: nb += merge(cs[0], rr)
    # 22 Nov (Vicent, LAS AGUAS DE ESPAÑA chronology): continuation rows. An orphan body row (text in ONE column only) joins the cell above in
    # that column (one multi-line cell) when the text above does not end a unit (ends with a hyphen, or without a final period / colon /
    # semicolon / number) or the orphan line is indented (>= CONT_INDENT_FRAC x line height) from the column's left text edge. Never in a key
    # column (>= KEY_NUM_FRAC of its filled cells numeric: years, quantities). Row groups (BODY_SPANS) stay as they are.
    ncm = 0
    if P['CONT_MERGE']:
        nc = len(xs) - 1; hdr_y2 = hb[0][3] if hb and (hb[0][3] - hb[0][1]) <= P['HDR_MAX_FRAC'] * H else -1   # an implausibly tall TATR header box is ignored
        rc2 = [sum((m['box'][1] + m['box'][3]) / 2 for m in r) / len(r) for r in rows]
        own = {}
        for x in cells:
            if x.get('merged'): continue
            for r_ in x['row_nums']:
                for c_ in x['column_nums']: own[(r_, c_)] = x
        txt = lambda x: ' '.join(w.get('text') or '' for w in sorted(x['words'], key=lambda w: (round(w['box'][1] / max(1, mh)), w['box'][0])))
        NUM = re.compile(r'^[\d\s.,:;\-–/()]+$')
        key = set()
        for c_ in range(nc):
            fc = [x for x in cells if not x.get('merged') and x['column_nums'] == [c_] and x['words']]
            if fc and sum(1 for x in fc if NUM.match(txt(x))) >= P['KEY_NUM_FRAC'] * len(fc): key.add(c_)
        left = {c_: min([min(w['box'][0] for w in x['words']) for x in cells if not x.get('merged') and x['column_nums'] == [c_] and x['words']] or [xs[c_]]) for c_ in range(nc)}
        bodyr2 = [r for r in range(len(rows)) if rc2[r] > hdr_y2]
        for r in bodyr2[1:]:
            st_ = [c_ for c_ in range(nc) if own.get((r, c_)) is not None and own[(r, c_)]['words'] and own[(r, c_)]['row_nums'][0] == r]
            if len(st_) != 1 or any(own.get((r, c_)) is not None and own[(r, c_)]['words'] and c_ not in st_ for c_ in range(nc)): continue
            c_ = st_[0]; cur = own[(r, c_)]; up = own.get((r - 1, c_))
            if os.environ.get('CONT_DEBUG'): print('CONTDBG', r, c_, c_ in key, len(cur['row_nums']), up is None, up is cur, bool(up and up['words']), up and len(up['column_nums']), up and txt(up)[-30:], '|', txt(cur)[:30], file=sys.stderr)
            if c_ in key or len(cur['row_nums']) != 1 or len(cur['column_nums']) != 1 or up is None or up is cur or not up['words'] or len(up['column_nums']) != 1: continue
            t_ = txt(up).rstrip(); fx = min(w['box'][0] for w in cur['words'])
            ends = bool(re.search(r'[.:;]$', t_)) or bool(re.search(r'\d$', t_))
            cont = t_.endswith(('-', '¬', '=')) or not ends; indent = fx - left[c_] >= P['CONT_INDENT_FRAC'] * mh
            if not (cont or indent): continue
            up['row_nums'] = sorted(set(up['row_nums'] + [r])); up['words'] += cur['words']; cur['merged'] = True
            up['bbox'] = [min(up['bbox'][0], cur['bbox'][0]), min(up['bbox'][1], cur['bbox'][1]), max(up['bbox'][2], cur['bbox'][2]), max(up['bbox'][3], cur['bbox'][3])]
            up['polygon'] = [[up['bbox'][0], up['bbox'][1]], [up['bbox'][2], up['bbox'][1]], [up['bbox'][2], up['bbox'][3]], [up['bbox'][0], up['bbox'][3]]]
            own[(r, c_)] = up; ncm += 1
    cells = [x for x in cells if not x.get('merged')]
    body = [r for r in range(len(rows)) if not hb or (sum((m['box'][1] + m['box'][3]) / 2 for m in rows[r]) / len(rows[r])) > hb[0][3]]
    filled = collections.Counter(x['row_nums'][0] for x in cells if x['words'] and len(x['row_nums']) == 1)
    info.update(cont_merged=ncm, column_fix=cfix, cols=len(xs) - 1, words=nw, words_crossing_separator=cross, header_spans=nsp, body_spans=nb, body_rows=len(body), orphan_body_rows=sum(1 for r in body if filled.get(r, 0) == 1))
    return cells, info


if __name__ == '__main__':
    kv = [a for a in sys.argv[1:] if '=' in a and a.split('=')[0] in PARAMS]
    for a in kv: k, v = a.split('=', 1); PARAMS[k] = type(PARAMS[k])(v) if not isinstance(PARAMS[k], str) else v
    args = [a for a in sys.argv[1:] if a not in kv]; D_, TR, OUT = args[:3]
    from PIL import Image
    Image.MAX_IMAGE_PIXELS = None
    T = json.load(open(TR))['dets']; out = {}
    for t in json.load(open(f'{D_}/tables.json')):
        W, H = Image.open(f"{D_}/{t['image']}").size
        cells, info = build(t, T.get(t['id'], []), W, H)
        out[t['id']] = dict(cells=cells, info=info)
    json.dump(dict(params=PARAMS, tatr=TR, tables=out), open(OUT, 'w'))
    print(OUT, {k: v['info'] for k, v in list(out.items())[:6]})
