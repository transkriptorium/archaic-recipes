# source: archAIc printed-docs pipeline, runners/bne/book_grid.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""30 Nov (Vicent, cell-IoU acceptance test): the grid of a Gipuzkoa index page, built from the page's own ruling -- columns on the printed
vertical rules (the book's template fills a rule the page does not show), rows = one per index entry, from the rule under the printed column
heads to where the printed rules end (or the last handwriting), entry boundaries on the clerk's drawn rules or in the gap before an entry's
first line. Used by table_pass instead of table_matrix on the pages of a Gipuzkoa run (TABLE_BOOK_K set; BOOK_GRID=1); BNE never reaches it.

build(gray, off_x, lines, W, H, book) -> (cells, info), the table_matrix cell format (crop coordinates of the table block):
  gray   uint8 page crop (Sauvola), wider than the block by off_x px on the left (the frame may lie outside the block)
  lines  table_pass lines (boxes in block-crop coordinates, words with 'box' / 'text' / 'el')
  W, H   the block crop's size (H already extended to the frame's foot); book = {k, seps, b_px} or None
Every word lands in exactly one cell; words above the table top form the head row (row 0)."""
import os, re
import cv2
import numpy as np
from table_matrix import DITTO, LEADER, NUMW, NUMW_PREF, HEADW, HUNDREDS, _runs

E = lambda k, d: float(os.environ.get(k, d))
VRULE_COV = E('BG_VRULE_COV', '0.35')     # a printed column rule: vertical-rule ink over >= this share of the body's bands
VBAND = int(E('BG_VBAND', '120'))         # band height (px) for following a rule down the page
VTRACK = int(E('BG_VTRACK', '25'))        # a rule moves at most this much (px) from band to band
HRULE_COV = E('BG_HRULE_COV', '0.45')     # a drawn / printed horizontal rule crosses >= this share of the table width
TPL_WIN = E('BG_TPL_WIN', '0.025'); HSTEP = int(E('BG_HSTEP', '12')); HSOLID = E('BG_HSOLID', '0.5'); HCOVER = E('BG_HCOVER', '0.45'); HTHICK = E('BG_HTHICK', '2'); INK_DIGIT = E('BG_INK_DIGIT', '0.07'); STRIP_MAX = E('BG_STRIP_MAX', '0.08'); GAP_PITCH = E('BG_GAP_PITCH', '0.9'); INK_TOKENS = os.environ.get('BG_INK_TOKENS', '0') == '1'; CHAIN_ONLY = os.environ.get('BG_CHAIN_ONLY', '1') == '1'; DRAWN_EXTRA = int(E('BG_DRAWN_EXTRA', '2')); RUN_MIN = int(E('BG_RUN_MIN', '40')); RUN_COV = E('BG_RUN_COV', '0.45'); RUN_JIT = int(E('BG_RUN_JIT', '5')); RUN_SL = E('BG_RUN_SL', '0.03'); SEG_THICK = E('BG_SEG_THICK', '1.8'); SEG_FRAC = E('BG_SEG_FRAC', '0.55'); SEG_DY = E('BG_SEG_DY', '25'); SEG_COLS = int(E('BG_SEG_COLS', '2')); BG_PEN_CC = os.environ.get('BG_PEN_CC', '1') == '1'; RUN_STEP = E('BG_RUN_STEP', '0.0025'); FULL_COV = E('BG_FULL_COV', '0.85'); HEAD_TOL = E('BG_HEAD_TOL', '0.15'); CHAIN_TOL = int(E('BG_CHAIN_TOL', '10')); DRAWN_FAR = E('BG_DRAWN_FAR', '2.0')        # template separator <-> page rule match window (fraction of the template's px span)
GAP_END = int(E('BG_GAP_END', '150')); VKER = int(E('BG_VKER', '60'))   # vertical-rule opening height (px)     # a rule's foot: no rule ink for this many px further down
TITLE = re.compile(r'colegio|notarial|pamplona|distrito|notar[ií]a|residencia|[ií]ndice|escrituras|matrices|protocolo|corriente|autorizad|durante|presente', re.I)


def _num_word(t):
    t = re.sub(r'[^\wáéíóúñ]', '', t.lower())
    return bool(t) and (bool(re.match(r'^\d{1,4}$', t)) or t in NUMW or t.startswith(NUMW_PREF))


def _fit(pts):
    pts = np.array(pts, float)
    for _ in range(3):
        A = np.c_[np.ones(len(pts)), pts[:, 0]]; c, *_ = np.linalg.lstsq(A, pts[:, 1], rcond=None); res = np.abs(A @ c - pts[:, 1])
        if len(pts) <= 4 or res.max() < 4: break
        pts = pts[res < max(4.0, np.percentile(res, 80))]
    return float(c[0]), float(c[1])


def _vrules(vr, y0, y1):
    """printed vertical rules between y0 and y1: [(a, b, cover)] with x = a + b * y. Seeds are rule peaks of each VBAND-high band (a leaning or
    curved rule spreads over many columns of the whole-height profile); each seed is followed band by band up and down (+-VTRACK px)"""
    W = vr.shape[1]; bands = list(range(y0, max(y0 + 1, y1 - VBAND // 2), VBAND)); out = []
    prof = {yb: vr[yb:yb + VBAND].mean(axis=0) for yb in bands}
    def track(i0, x0):
        pts = [(bands[i0] + VBAND / 2, x0)]
        for seq in (range(i0 + 1, len(bands)), range(i0 - 1, -1, -1)):
            x_ = x0
            for i in seq:
                lo, hi = max(0, int(x_ - VTRACK)), min(W, int(x_ + VTRACK) + 1); p = prof[bands[i]][lo:hi]
                if p.size and p.max() >= 0.5: x_ = lo + float(np.mean(np.where(p >= 0.8 * p.max())[0])); pts.append((bands[i] + VBAND / 2, x_))
        return pts
    for i0, yb in enumerate(bands):
        for s, e in _runs(prof[yb] >= 0.5):
            x0 = (s + e - 1) / 2
            if any(abs(r[0] + r[1] * (yb + VBAND / 2) - x0) < 15 for r in out): continue
            pts = track(i0, x0); cov = len(pts) / max(1, len(bands))
            if cov >= VRULE_COV and len(pts) >= 2: a, b = _fit(pts); out.append((a, b, cov))
    out.sort(key=lambda r: r[0] + r[1] * (y0 + y1) / 2); merged = []
    for r in out:   # a double rule (or one rule found twice) is one column edge: its middle
        if merged and abs((r[0] - merged[-1][0]) + (r[1] - merged[-1][1]) * (y0 + y1) / 2) < 18:
            m = merged[-1]; merged[-1] = ((m[0] + r[0]) / 2, (m[1] + r[1]) / 2, max(m[2], r[2]))
        else: merged.append(r)
    return merged


def _hrules(ink, xl, xr, W):
    """drawn / printed horizontal rules crossing >= HRULE_COV of [xl, xr]: [(c, d)] with y = c + d * x. Each candidate is followed band by
    band from every band's peak, keeping to the peak nearest the running y (+-HSTEP px: a dotted guide line or a text stroke further away is
    never mixed in); the longest consistent track is fitted"""
    hr = cv2.morphologyEx(ink, cv2.MORPH_OPEN, np.ones((1, max(15, W // 30)), np.uint8))
    xl, xr = int(max(0, xl)), int(min(W, xr)); band = 150; bands = list(range(xl, max(xl + 1, xr - band // 2), band))
    if xr - xl < 2 * band: return []
    prof = (hr[:, xl:xr] > 0).mean(axis=1); out = []
    hrd = cv2.dilate(hr, np.ones((5, 1), np.uint8))   # a rule climbing a few px across a band still fills one row of the thickened mask
    peaks = {xb: [(a_ + b_) / 2 for a_, b_ in _runs(hrd[:, xb:xb + band].mean(axis=1) >= 0.35)] for xb in bands}
    for s_, e_ in _runs(prof >= 0.08):
        yy = (s_ + e_) / 2
        if any(abs(c + d * (xl + xr) / 2 - yy) < 20 for c, d in out): continue
        best = None
        for i0, xb in enumerate(bands):
            near = [q for q in peaks[xb] if abs(q - yy) <= 40]
            if not near: continue
            y0 = min(near, key=lambda q: abs(q - yy)); trk = [(xb + band / 2, y0)]
            for seq in (bands[i0 + 1:], bands[:i0][::-1]):
                yc = y0
                for x2 in seq:
                    nn = [q for q in peaks[x2] if abs(q - yc) <= HSTEP]
                    if nn: yc = min(nn, key=lambda q: abs(q - yc)); trk.append((x2 + band / 2, yc))
            if best is None or len(trk) > len(best): best = trk
        if best and len(best) >= HRULE_COV * len(bands) and len(best) >= 2:
            c, d = _fit(best)
            xs_ = np.arange(min(p[0] for p in best) - band // 2, max(p[0] for p in best) + band // 2, 2).astype(int); xs_ = xs_[(xs_ >= 0) & (xs_ < W)]
            ys_ = np.clip(np.round(c + d * xs_).astype(int), 2, ink.shape[0] - 3)
            solid = float(np.mean([ink[y_ - 2:y_ + 3, x_].any() for x_, y_ in zip(xs_, ys_)])) if len(xs_) else 0.0
            if solid < HSOLID: continue   # 30 Nov: a printed dotted guide line (about half ink) is not a rule
            xa_ = np.arange(xl, xr, 2); ya_ = np.clip(np.round(c + d * xa_).astype(int), 2, ink.shape[0] - 3)
            if float(np.mean([hr[y_ - 2:y_ + 3, x_].any() for x_, y_ in zip(xa_, ya_)])) < HCOVER: continue   # a rule crosses the table (an underline / flourish does not)
            th_ = [int(hr[y_ - 8:y_ + 9, x_].sum()) for x_, y_ in zip(xa_, ya_) if 8 <= y_ < ink.shape[0] - 9 and hr[y_ - 8:y_ + 9, x_].any()]
            if not th_ or float(np.median(th_)) < HTHICK: continue   # 30 Nov: a printed guide line (1 px) is not the clerk's pen rule (>= 2 px)
            if not any(abs(c + d * (xl + xr) / 2 - (c2 + d2 * (xl + xr) / 2)) < 20 for c2, d2 in out): out.append((c, d))
    return sorted(out, key=lambda h: h[0] + h[1] * (xl + xr) / 2)


def _hrules_runs(ink, xl, xr, slope):
    """30 Nov (Vicent): horizontal rules from a histogram of CONTINUOUS black runs, along the page's slant. The ink is sheared so that lines
    perpendicular to the column rules (x = a + slope*y) become rows (y' = y + slope*x); per row, the share of [xl, xr] covered by runs of
    >= RUN_MIN px (dotted guide lines and handwriting give short runs) is the rule score; rows scoring >= RUN_COV form a rule. Returns
    [(c, d, cov, thick)] with y = c + d*x in crop coordinates; thick = rows of the rule (a printed guide line 1, a pen rule >= 2)."""
    H_, W_ = ink.shape; xl, xr = int(max(0, xl)), int(min(W_, xr))
    if xr - xl < 50: return []
    gx, gy = np.meshgrid(np.arange(W_, dtype=np.float32), np.arange(H_, dtype=np.float32))
    sh = cv2.remap(ink, gx, gy - np.float32(slope) * gx, cv2.INTER_NEAREST, borderMode=cv2.BORDER_CONSTANT, borderValue=0)[:, xl:xr]
    run_min = max(RUN_MIN, int(0.02 * (xr - xl)))
    long_ = cv2.morphologyEx(sh, cv2.MORPH_OPEN, np.ones((1, run_min), np.uint8))   # keeps only runs >= run_min px
    raw = long_.mean(axis=1)                                     # per row: share covered by long runs
    sc = cv2.dilate(long_, np.ones((RUN_JIT, 1), np.uint8)).mean(axis=1)   # +-RUN_JIT/2 rows: a pen line wanders a little
    out = []
    for a, b in _runs(sc >= RUN_COV):
        pk = float(raw[a:b].max()) if b > a else 0.0
        thick = int((raw[a:b] >= 0.5 * pk).sum()) if pk > 0 else 0
        yc = a + float(np.argmax(sc[a:b] + 1e-3 * raw[a:b]))
        out.append((yc + slope * 0.0, -slope, float(sc[a:b].max()), thick))   # sheared row y' = y + slope*x  ->  y = y' - slope*x
    return [(c, d, cov, t) for c, d, cov, t in out]


HEADH = {}   # book -> header band heights (frame top rule -> rule under the heads) seen on its pages in this run


def build(gray, off_x, lines, W, H, book):
    info = dict(group_mode='book grid', grid='book_grid')
    Wb = gray.shape[1]; ink = (gray < 128).astype(np.uint8)
    words = []
    for l in lines:
        for q in l['words']:
            b = q['box']; words.append(dict(q=q, x0=b[0] + off_x, y0=b[1], x1=b[2] + off_x, y1=b[3], t=(q.get('text') or '').strip()))
    if not words: return None, dict(info, cols=0)
    mh = max(8.0, float(np.median([w['y1'] - w['y0'] for w in words])))
    for w in words: w['cx'] = (w['x0'] + w['x1']) / 2; w['cy'] = (w['y0'] + w['y1']) / 2
    # ---- columns: page rules, the book's template filling the ones the page does not show
    vr = cv2.morphologyEx(cv2.morphologyEx(ink, cv2.MORPH_CLOSE, np.ones((5, 1), np.uint8)), cv2.MORPH_OPEN, np.ones((VKER, 1), np.uint8))   # short: a leaning rule stays
    tx0, tx1 = min(w['x0'] for w in words), max(w['x1'] for w in words)
    R = [r for r in _vrules(vr, int(0.1 * H), int(0.9 * H)) if tx0 - 0.15 * (tx1 - tx0) <= r[0] + r[1] * H / 2 <= tx1 + 0.15 * (tx1 - tx0)]
    ym = H / 2; X = lambda r, y=None: r[0] + r[1] * (ym if y is None else y)
    slope = float(np.median([r[1] for r in R])) if R else 0.0
    T = [float(f) for f in (book or {}).get('seps') or []]
    seps = None
    if T and len(R) >= 2:
        RX = [X(r) for r in R]; b0 = float((book or {}).get('b_px') or 0) or None
        best = (0, 1e9, None, None)
        for i in range(len(RX)):
            for j in range(i + 1, len(RX)):
                for p in range(len(T)):
                    for q in range(p + 1, len(T)):
                        b = (RX[j] - RX[i]) / (T[q] - T[p])
                        if b <= 0 or (b0 and abs(b / b0 - 1) > 0.08) or (not b0 and not 0.6 * (tx1 - tx0) <= b <= 1.6 * Wb): continue
                        a = RX[i] - b * T[p]; win = TPL_WIN * b
                        d = [min(abs(a + b * f - x) for x in RX) for f in T]; n = sum(1 for v in d if v <= win); res = sum(v for v in d if v <= win)
                        if (n, -res) > (best[0], -best[1]): best = (n, res, a, b)
        if best[2] is not None and best[0] >= max(2, (len(T) + 1) // 2):
            a, b = best[2], best[3]; win = TPL_WIN * b; seps = []
            for f in T:
                e = a + b * f
                if e < 0.3 * mh or e > Wb - 0.3 * mh: continue   # a template separator outside the image: that column is cut off
                near = [r for r in R if abs(X(r) - e) <= win]
                if near: seps.append(min(near, key=lambda r: abs(X(r) - e))); continue
                cross = sum(1 for w in words if w['x0'] < e - 6 and w['x1'] > e + 6)   # 30 Nov: words written across it = no column edge here
                if cross >= 3: info['tpl_dropped'] = info.get('tpl_dropped', 0) + 1; continue
                seps.append((e - slope * ym, slope, 0.0))
            info.update(tpl_fit=[best[0], len(T)], tpl_scale=round(b, 1))
    if seps is None:   # no template (or it does not fit this page): the page's own strong rules inside the text extent
        seps = [r for r in R if r[2] >= 0.6 and tx0 + 0.5 * mh < X(r) < tx1 - 0.5 * mh]; info['col_source'] = 'page rules'
    else: info['col_source'] = 'template + page rules'
    if not seps: return None, dict(info, cols=0)
    s0, sN = X(seps[0]), X(seps[-1]); span = max(sN - s0, 1.0)
    left = [r for r in R if s0 - 0.25 * span <= X(r) <= s0 - 0.015 * span]; right = [r for r in R if sN + 0.02 * span <= X(r) <= sN + 0.7 * span]
    # the frame: the nearest strong rule beyond the outer separators; none = a column cut off at the image edge (it reaches the edge when it
    # holds words) or no column there
    wl = [w for w in words if w['cx'] < s0]; wr = [w for w in words if w['cx'] > sN]
    if left: L0 = max(left, key=lambda r: X(r))
    elif wl: L0 = (max(0.0, min(w['x0'] for w in wl) - 8), 0.0, 0.0) if min(w['x0'] for w in wl) > 0.02 * Wb else (0.0, 0.0, 0.0)
    else: L0 = None
    if right: RN = min(right, key=lambda r: X(r))
    elif wr: RN = (min(float(Wb - 1), max(w['x1'] for w in wr) + 8), 0.0, 0.0)
    else: RN = None
    edges = ([L0] if L0 else []) + list(seps) + ([RN] if RN else [])
    tw_ = X(edges[-1]) - X(edges[0])
    for side in (0, -1):   # 30 Nov: an outer strip (the page's edge, the gutter) narrower than STRIP_MAX of the table holding < 2 words is not a column
        if len(edges) < 4: break
        a_, b_ = (edges[0], edges[1]) if side == 0 else (edges[-2], edges[-1])
        sw_ = [w for w in words if X(a_, w['cy']) < w['cx'] < X(b_, w['cy']) and w['t'] and not LEADER.match(w['t'])]
        if any(HEADW.match(re.sub(r'[^\wáéíóúñ]', '', w['t'])) or re.match(r'(?i)^(folios?|comprende|orden|n[uú]mero|cuant[ií]a)', w['t']) for w in sw_): continue   # a printed column head: a column
        if len(edges) - 2 < int((book or {}).get('k') or 0): break   # never below the book's column count
        if X(b_) - X(a_) < STRIP_MAX * tw_ and len(sw_) < 2:
            edges = edges[1:] if side == 0 else edges[:-1]; info['strips_dropped'] = info.get('strips_dropped', 0) + 1
    nc = len(edges) - 1; info['cols'] = nc
    colx = lambda c, y: edges[c][0] + edges[c][1] * y
    def colof(w):
        for c in range(nc):
            if w['cx'] < colx(c + 1, w['cy']): return c
        return nc - 1
    xl, xr = X(edges[0]), X(edges[-1])
    # ---- the table's top: the rule under the printed column heads (the lowest full-width rule within the head band)
    xc_ = (xl + xr) / 2; allr = []
    for sl_ in np.arange(-RUN_SL, RUN_SL + 1e-9, RUN_STEP):   # each rule takes the slant where its run histogram peaks
        allr += [(c + d * xc_, c, d, cov, t) for c, d, cov, t in _hrules_runs(ink, xl, xr, float(sl_))]
    allr.sort(key=lambda r: r[0]); HR4 = []; grp = []
    for r in allr + [None]:
        if r is not None and grp and r[0] - grp[-1][0] <= 15: grp.append(r); continue
        if grp:
            b_ = max(grp, key=lambda q: (q[3], q[4])); HR4.append((b_[1], b_[2], b_[3], b_[4]))
        grp = [r] if r is not None else []
    HY = lambda h, x=None: h[0] + h[1] * ((xl + xr) / 2 if x is None else x)
    HR = [(c, d) for c, d, cov, t in HR4]; info['hr'] = [(int(c), round(cov, 2), t) for c, d, cov, t in HR4][:30]
    hrm_ = cv2.morphologyEx(ink, cv2.MORPH_OPEN, np.ones((1, max(15, Wb // 30)), np.uint8))
    def _thick(c, d):   # the rule's ink thickness along it: median vertical extent of horizontal-rule ink within +-8 rows (a printed guide line 1 px)
        th = []
        for x_ in range(int(xl) + 10, int(xr) - 10, 6):
            y_ = int(round(c + d * x_))
            if 8 <= y_ < ink.shape[0] - 9 and hrm_[y_ - 8:y_ + 9, x_].any(): th.append(int(hrm_[y_ - 8:y_ + 9, x_].sum()))
        return float(np.median(th)) if len(th) >= 5 else 0.0
    HR4 = [(c, d, cov, _thick(c, d)) for c, d, cov, t in HR4]; info['hr'] = [(int(c), round(cov, 2), t) for c, d, cov, t in HR4][:30]
    PEN = [(c, d) for c, d, cov, t in HR4 if t >= HTHICK]
    # 30 Nov (Vicent): the clerk's row rules are drawn column by column: with the vertical rules removed, each piece is one long thin connected
    # component spanning most of its column. A row rule = such pieces at one height (along the slant) in >= SEG_COLS columns.
    vmask = cv2.dilate(vr, np.ones((1, 9), np.uint8)); nov = ink & (1 - (vmask > 0)).astype(np.uint8)
    n_, lab_, st_, _ = cv2.connectedComponentsWithStats(nov, connectivity=8); segs = []
    for i_ in range(1, n_):
        x_, y_, w_, h_, a_ = st_[i_]
        if w_ < 60 or h_ > max(0.8 * mh, 0.06 * w_ + 12) or a_ / w_ < SEG_THICK: continue
        cy_ = y_ + h_ / 2; c_ = None
        for cc in range(nc):
            l_, r_ = colx(cc, cy_), colx(cc + 1, cy_)
            if l_ - 15 <= x_ and x_ + w_ <= r_ + 15: c_ = cc; break
        if c_ is None or w_ < SEG_FRAC * (colx(c_ + 1, cy_) - colx(c_, cy_)): continue
        ys_, xs_ = np.where(lab_[y_:y_ + h_, x_:x_ + w_] == i_)
        A_ = np.c_[np.ones(len(xs_)), xs_ + x_]; cf_, *_ = np.linalg.lstsq(A_, ys_ + y_, rcond=None)
        segs.append((float(cf_[0] + cf_[1] * (xl + xr) / 2), float(cf_[0]), float(cf_[1]), c_, int(w_)))
    segs.sort(); PENCC = []; grp = []
    for sg in segs + [None]:
        if sg is not None and grp and sg[0] - grp[-1][0] <= SEG_DY: grp.append(sg); continue
        if grp and len({g_[3] for g_ in grp}) >= SEG_COLS:
            wt = np.array([g_[4] for g_ in grp], float); d_ = float(np.average([g_[2] for g_ in grp], weights=wt)); yc_ = float(np.average([g_[0] for g_ in grp], weights=wt))
            PENCC.append((yc_ - d_ * (xl + xr) / 2, d_))
        grp = [sg] if sg is not None else []
    info['pen_cc'] = [int(HY(h)) for h in PENCC]
    if BG_PEN_CC: PEN = sorted(PENCC + [h for h in PEN if all(abs(HY(h) - HY(q)) > SEG_DY for q in PENCC)], key=HY)   # union: a piece touching handwriting is lost to the components, not to the histogram   # pen rules / printed frame rules; 1-row printed guide lines are not
    FULL = [(c, d) for c, d, cov, t in HR4 if cov >= FULL_COV]   # printed full-width rules (frame top, under the heads)
    heads = [w for w in words if HEADW.match(re.sub(r'[^\wáéíóúñ]', '', w['t'])) and w['cy'] < 0.5 * H]
    if heads:   # the printed head band = the densest cluster of head words (a handwritten 'documento' / 'Lugar' further down is not a head)
        hs_ = sorted(heads, key=lambda w: w['cy'])
        best_ = max(range(len(hs_)), key=lambda i: (sum(1 for v in hs_ if hs_[i]['cy'] <= v['cy'] <= hs_[i]['cy'] + 5 * mh), -i))
        heads = [v for v in hs_ if hs_[best_]['cy'] <= v['cy'] <= hs_[best_]['cy'] + 5 * mh]
        if len(heads) < 2: heads = []
    top_rule = None
    bname = (book or {}).get('name')
    if heads:
        hb = float(np.median([w['y1'] for w in heads])); ht = min(w['y0'] for w in heads)   # median: a lower handwritten 'Lugar' is not the head band's bottom
        cand = [h for h in FULL if hb - 0.3 * mh <= HY(h) <= hb + 3 * mh] or [h for h in HR if hb - 0.3 * mh <= HY(h) <= hb + 3 * mh]
        ftop = [h for h in FULL if ht - 4 * mh <= HY(h) < ht]   # the frame's top rule above the heads
        med = float(np.median(HEADH[bname])) if bname and len(HEADH.get(bname, [])) >= 3 else None
        if ftop and med:   # 30 Nov (Vicent): the printed head band has one height per book: the rule under it lies that far below the frame top
            ft = max(ftop, key=HY); want = HY(ft) + med
            near = [h for h in cand if abs(HY(h) - want) <= HEAD_TOL * med]
            top_rule = min(near, key=lambda h: abs(HY(h) - want)) if near else (ft[0] + med, ft[1]); info['head_fixed'] = 1
        else:
            top_rule = min(cand, key=HY) if cand else (hb + 0.3 * mh, 0.0)
        if ftop and bname and cand and top_rule in cand: HEADH.setdefault(bname, []).append(HY(top_rule) - HY(max(ftop, key=HY)))
    else:
        cand = [h for h in HR if HY(h) <= 0.2 * H and not any(w['cy'] < HY(h) - 0.5 * mh and _num_word(w['t'].split()[0] if w['t'] else '') for w in words)]
        top_rule = max(cand, key=HY) if cand else (min(w['y0'] for w in words) - 0.3 * mh, 0.0)
    top = HY(top_rule); info['top'] = int(top); info['heads'] = len(heads)
    if heads:   # 30 Nov: every printed column has its head; an outer 'column' with no word in the head band lies beyond the frame
        hb_ = [w for w in words if w['cy'] < top - 0.2 * mh and w['cy'] > min(v['y0'] for v in heads) - 3 * mh and sum(ch.isalpha() for ch in w['t']) >= 3]   # printed heads are words
        for side in (0, -1):
            if len(edges) - 2 < max(2, int((book or {}).get('k') or 0)): break
            c_ = 0 if side == 0 else len(edges) - 2
            if not any(X(edges[c_], w['cy']) < w['cx'] < X(edges[c_ + 1], w['cy']) for w in hb_):
                edges = edges[1:] if side == 0 else edges[:-1]; info['headless_dropped'] = info.get('headless_dropped', 0) + 1
        nc = len(edges) - 1; info['cols'] = nc
    kb_ = int((book or {}).get('k') or 0)
    while not heads and kb_ >= 2 and len(edges) - 1 > kb_:   # no heads in the block: the book's column count; the outer column with fewer words goes
        cnt = lambda c: sum(1 for w in words if X(edges[c], w['cy']) < w['cx'] < X(edges[c + 1], w['cy']) and w['t'] and not LEADER.match(w['t']))
        edges = edges[1:] if cnt(0) < cnt(len(edges) - 2) else edges[:-1]; info['k_dropped'] = info.get('k_dropped', 0) + 1
    nc = len(edges) - 1; info['cols'] = nc
    body = [w for w in words if w['cy'] > top + 0.2 * mh]
    # a written title under the printed heads (the book's first page: Colegio Notarial ... Indice ...) is not an entry: the table starts at
    # the first full-width rule below it
    tl = [w for w in body if TITLE.search(w['t'])]
    if len(tl) >= 3:
        ty = max(w['y1'] for w in tl); cand = [h for h in HR if ty - 0.5 * mh <= HY(h) <= ty + 4 * mh]
        if cand: top_rule = min(cand, key=HY); top = HY(top_rule); body = [w for w in words if w['cy'] > top + 0.2 * mh]; info['title_rows'] = True
    # ---- the table's foot: where the inner printed rules end, or the last handwriting below them
    ends = []
    for r in seps:
        y_, gap, last = int(min(H - 1, max(top + mh, 0.5 * H))), 0, None
        while y_ < H and gap < GAP_END:
            x_ = int(round(X(r, y_))); hit = vr[y_, max(0, x_ - 6):x_ + 7].any() if 0 <= x_ < Wb else False
            if hit: last = y_; gap = 0
            else: gap += 1
            y_ += 1
        if last: ends.append(last)
    foot = float(np.median(ends)) if ends else float(H - 1)
    if body: foot = max(foot, max(w['y1'] for w in body) + 4)
    foot = min(foot, float(H - 1))
    # ---- entries: an order number in the first column, the clerk's drawn rule, or (no number column) a new place / day
    def firsts(c):   # the first word of each handwritten line in column c, top to bottom
        by = {}
        for w in body:
            if colof(w) == c and w['t']: by.setdefault(id(w['q'].get('line')), []).append(w)
        return sorted((min(v, key=lambda w: w['x0']) for v in by.values()), key=lambda w: w['y0'])
    dif = []   # 30 Nov: the line pitch WITHIN a column (lines of different columns interleave in y and halve a page-wide estimate)
    for c in range(nc):
        ys_ = sorted({round(w['y0']) for w in body if colof(w) == c})
        dif += [b_ - a_ for a_, b_ in zip(ys_, ys_[1:]) if 0.6 * mh < b_ - a_ < 3 * mh]
    pitch = float(np.median(dif)) if dif else 1.6 * mh; info['pitch'] = int(pitch)
    def gap_starts(ws, keep):   # tokens that resume column c after empty lines (an entry's first line); lines right below continue it
        out, prev = [], None   # 30 Nov: the gap is measured from the previous token's BOTTOM (a number's flourish below its box is not a gap)
        for w in ws:
            if keep(w) and (prev is None or w['y0'] - max(prev['y1'], prev['y0'] + 0.6 * mh) > GAP_PITCH * pitch): out.append(w['y0'])
            prev = w if prev is None else (w if w['y1'] > prev['y1'] else dict(prev, y0=w['y0']))
        return out
    drawn = [h for h in PEN if top + 0.8 * mh < HY(h) < foot - 0.5 * mh]
    f0 = firsts(0); h0 = [w['t'].lower() for w in heads if colof(w) == 0]
    numcol = not any(re.match(r'^(lugar|d[ií]a)', t) for t in h0)   # the first column is the order number unless its printed head says otherwise
    starts = []; strong = []; ink_c = []; pd_c = []; weak = []
    if numcol:
        # order numbers: digits (a short value read several times is a ditto mark, not a number), or a number in words starting after a gap
        dig = [w for w in f0 if re.match(r'^\d{1,4}[.,º°]?$', w['t'])]
        vals = [re.sub(r'\D', '', w['t']) for w in dig]
        starts += [w['y0'] for w, v in zip(dig, vals) if not (len(v) <= 2 and vals.count(v) >= 2)]
        # strong starts: digits on a chain rising by 1..3 per entry (the facing page's numbers or a ditto read as 1 / 11 are off it)
        dv = [(w['y0'], int(v)) for w, v in zip(dig, vals) if v]; ch_ = {}
        for i_, (y_, v_) in enumerate(dv):
            ch_[i_] = max([ch_[j_] + [i_] for j_ in range(i_) if 1 <= v_ - dv[j_][1] <= 3 and dv[j_][0] < y_ - 0.5 * mh] or [[i_]], key=len)
        best_ = max(ch_.values(), key=len) if ch_ else []
        strong = [dv[i_][0] for i_ in best_] if len(best_) >= 2 else []
        if strong:   # a digit off the chain but within CHAIN_TOL of the value expected at its place (283 read as 273) is an order number too
            cv_ = [(dv[i_][0], dv[i_][1]) for i_ in best_]
            for y_, v_ in dv:
                if y_ in strong: continue
                lo_ = max([v2 for y2, v2 in cv_ if y2 < y_] or [-10 ** 6]) + 1; hi_ = min([v2 for y2, v2 in cv_ if y2 > y_] or [10 ** 6]) - 1
                if lo_ <= hi_ and lo_ - CHAIN_TOL <= v_ <= hi_ + CHAIN_TOL and (hi_ < 10 ** 5 or v_ <= lo_ + CHAIN_TOL): strong.append(y_)
            strong.sort()
        nw = lambda w: (lambda t: bool(t) and not t.isdigit() and (_num_word(t) or (w['t'][:1].isupper() and len(t) >= 3 and any(n.startswith(t) for n in NUMW))))(re.sub(r'[^\wáéíóúñ]', '', w['t'].lower()))
        # the number column's ink that no read word covers (a number the line finder or the reader missed): one token per line of ink
        tok = []
        if nc >= 2:   # 30 Nov: as starts only with BG_INK_TOKENS=1 -- dittos, flourishes and guide-line dots leave unread ink on most pages
            xa_, xb_ = int(max(0, min(colx(0, top), colx(0, foot)) + 8)), int(min(Wb, max(colx(1, top), colx(1, foot)) - 8))
            sub = ink[int(top + 0.2 * mh):int(foot), xa_:xb_].copy()
            if sub.size:
                sub[:, :] &= (1 - cv2.dilate(cv2.morphologyEx(sub, cv2.MORPH_OPEN, np.ones((max(15, int(1.5 * mh)), 1), np.uint8)), np.ones((1, 7), np.uint8))).astype(np.uint8)   # no vertical rules
                sub[:, :] &= (1 - cv2.dilate(cv2.morphologyEx(sub, cv2.MORPH_OPEN, np.ones((1, max(15, (xb_ - xa_) // 2)), np.uint8)), np.ones((5, 1), np.uint8))).astype(np.uint8)   # no guide lines
                for v in body:   # read words are read
                    if v['x1'] > xa_ and v['x0'] < xb_: sub[int(max(0, v['y0'] - top - 0.2 * mh - 4)):int(max(0, v['y1'] - top - 0.2 * mh + 4)), int(max(0, v['x0'] - xa_)):int(max(0, v['x1'] - xa_))] = 0
                rp = sub.sum(axis=1); y0_ = int(top + 0.2 * mh)
                for a_, b_ in _runs(rp > 0):
                    if tok and a_ + y0_ - tok[-1][1] < 0.5 * mh: tok[-1] = (tok[-1][0], b_ + y0_, tok[-1][2] + int(rp[a_:b_].sum()))
                    else: tok.append((a_ + y0_, b_ + y0_, int(rp[a_:b_].sum())))
                tok = [t_ for t_ in tok if t_[1] - t_[0] >= 0.4 * mh and t_[2] >= INK_DIGIT * mh * mh]
        info['ink_tokens'] = [int(t_[0]) for t_ in tok]
        seq = sorted([dict(y0=w['y0'], y1=w['y1'], t=w['t'], ink=False) for w in f0] + [dict(y0=float(t_[0]), y1=float(t_[1]), t='', ink=True) for t_ in tok], key=lambda w: w['y0'])
        weak = gap_starts(seq, lambda w: (w['ink'] and INK_TOKENS) or nw(w))
        starts += weak
        ink_c = gap_starts(seq, lambda w: w['ink'])   # unread-number candidates (the 8B count decides)
        # an entry's first line also holds its place and day: where the place and day columns both start a token on one line and no order
        # number was read near it (a number the line finder missed), that line opens an entry
        hc = {re.sub(r'[^a-záéíóú]', '', w['t'].lower()): colof(w) for w in heads}
        cl_, cd_ = hc.get('lugar', 1 if nc >= 5 else None), next((v for k_, v in hc.items() if k_ in ('día', 'dia')), 2 if nc >= 5 else None)
        if cl_ is not None and cd_ is not None and cl_ != cd_ and max(cl_, cd_) < nc:
            isd = lambda t: bool(LEADER.match(t))   # 30 Nov: a ditto in 'Lugar' is an entry's place ('〃' = the same place)
            fl, fd = [w for w in firsts(cl_) if not isd(w['t'])], [w for w in firsts(cd_) if not isd(w['t'])]
            dayp = lambda t: bool(re.match(r'^(\d{1,2}\s?[º°ºª.oa]?|[“”"„〃]+|id\.?|idem\.?)$', t, re.I))
            for w in fl:
                if not (any(abs(v['y0'] - w['y0']) < 0.6 * mh and dayp(v['t']) for v in fd) and all(abs(w['y0'] - s_) > 1.5 * pitch for s_ in starts)): continue
                pd_c.append(w['y0'])
                # ... and the order-number column holds ink there that no read word covers (the number the line finder missed)
                ya_, yb_ = int(max(0, w['y0'] - 0.3 * mh)), int(min(ink.shape[0], w['y1'] + 0.3 * mh)); xa_, xb_ = int(colx(0, w['cy']) + 8), int(colx(1, w['cy']) - 8)
                if xb_ - xa_ < 10 or yb_ <= ya_: continue
                m_ = ink[ya_:yb_, max(0, xa_):xb_].copy()
                for v in body:
                    if v['x1'] > xa_ and v['x0'] < xb_ and v['y1'] > ya_ and v['y0'] < yb_: m_[int(max(0, v['y0'] - ya_)):int(max(0, v['y1'] - ya_)), int(max(0, v['x0'] - xa_)):int(max(0, v['x1'] - xa_))] = 0
                if m_.sum() >= INK_DIGIT * mh * mh:   # a thin pen digit ~0.1 mh², a dotted guide line across the cell < 0.04
                    starts.append(w['y0']); info.setdefault('pd_y', []).append(int(w['y0']))
        if CHAIN_ONLY and len(strong) >= 2:
            # 1 Dec (set 4): a rising chain of order numbers was read: it alone opens entries. Digits off it (a ditto read as 11, a day read in
            # the wrong column, the facing page's numbers) and place + day guesses are dropped; numbers in words count only where the chain has a
            # gap (an entry whose number is written in words)
            ys_ = sorted(strong)
            starts = list(ys_) + [y_ for y_ in weak if all(abs(y_ - s_) > 1.5 * pitch for s_ in ys_) and ys_[0] < y_ < ys_[-1] + 6 * pitch and not dig]
            info['chain_only'] = len(strong)
        info['entry_anchor'] = 'order numbers' if starts else None; info['f0'] = [w['t'] + '@' + str(int(w['y0'])) for w in f0][:30]
    if drawn and CHAIN_ONLY and numcol and len(strong) >= 2 and len(drawn) > len(strong) + DRAWN_EXTRA:
        # 1 Dec (set 4): far more 'drawn' rules than order numbers = the book's printed line ruling, not the clerk's entry rules
        drawn = [h for h in drawn if any(abs(HY(h) - s_) < 1.5 * pitch for s_ in strong)]; info['drawn_dense'] = 1
    if drawn:   # the clerk rules off the entries on this page: his rules are the boundaries (the order number may stand on an entry's second
        # line); only a stretch between two rules holding two order numbers (a rule he left out) is split at the second one
        cuts = [top] + [HY(h) for h in drawn] + [foot]; extra = []
        st_strong = strong if numcol else []
        for a_, b_ in zip(cuts, cuts[1:]):
            ins = [s_ for s_ in st_strong if a_ - 0.8 * mh < s_ < b_ - 0.5 * mh]   # a number written on the rule above belongs to this stretch
            extra += [s_ for s_ in ins[1:] if s_ > a_ + 1.0 * mh]
            if ins and ins[0] > a_ + DRAWN_FAR * pitch and any(a_ + 0.3 * mh < w['cy'] < ins[0] - 0.3 * mh for w in body): extra.append(ins[0])   # the clerk left out a rule
        nxt = lambda y_: min([HY(h) for h in drawn if HY(h) > y_ + 0.5 * mh] + [foot])
        starts = [HY(h) + 0.3 * mh for h in drawn if any(HY(h) < w['cy'] < nxt(HY(h)) for w in body)] + extra   # a rule with nothing below it closes the table
        info['entry_anchor'] = 'drawn rules'
    elif not starts:   # no order numbers (cut off): an entry opens where the place column (after a cut number column) resumes after empty lines
        for c in ([1] if numcol else [0]):
            if c >= nc: continue
            st_ = gap_starts(firsts(c), lambda w: not LEADER.match(w['t']) and not re.match(r'^[“”"„〃\'`´,]+$', w['t']))
            if st_: starts = st_; info['entry_anchor'] = f'place column {c}'; break
    st2 = []
    for s_ in sorted(starts):
        if not st2 or s_ - st2[-1] > 0.8 * mh: st2.append(s_)
    starts = st2
    vl = (book or {}).get('vlm')
    if vl is not None and not drawn:
        # 30 Nov (Vicent): the 8B's list of order numbers settles WEAK boundaries only: short of it, the best candidate (a place + day line,
        # then an unread number in the first column) opens an entry; over it, the weakest start (a place + day line, then a number in words)
        # goes. Digit order numbers on the rising chain are never removed.
        nv = len([v for v in vl if str(v).strip().lower() not in ('', 'cont', 'continuation')]); info['vlm_n'] = nv; info['grid_n'] = len(starts)
        far = lambda y_: all(abs(y_ - s_) > 1.5 * pitch for s_ in starts)
        cand = [(2, y_) for y_ in pd_c] + [(1, y_) for y_ in ink_c]
        while 0 < len(starts) < nv:   # a page with no numbered entry (a continuation) is not given one
            c_ = [(sc, y_) for sc, y_ in cand if far(y_)]
            if not c_: break
            sc, y_ = max(c_, key=lambda t: (t[0], -t[1])); starts = sorted(starts + [y_]); info['vlm_added'] = info.get('vlm_added', 0) + 1
        sset = set(strong)
        while len(starts) > nv:
            rm = [y_ for y_ in starts if y_ in weak and y_ not in sset]   # a place + day line with number ink stays (an unread number)
            if not rm: break
            starts.remove(rm[-1]); info['vlm_removed'] = info.get('vlm_removed', 0) + 1
    starts.sort()
    # a line of ditto marks just above an order number opens that entry (the clerk's '" " "' under the previous entry)
    for i, s in enumerate(starts):
        above = [w for w in body if s - 1.6 * mh < w['cy'] < s - 0.2 * mh]
        if above and len(above) >= 2 and all(DITTO.match(w['t']) or LEADER.match(w['t']) for w in above if w['t']): starts[i] = min(w['y0'] for w in above)
    # boundaries: the drawn rule between the two entries' text, else the middle of the gap above the entry's first line
    bounds = []
    for s in starts:
        above = [w['y1'] for w in body if w['cy'] < s - 0.1 * mh and (not bounds or w['cy'] > HY(bounds[-1]))]
        lo_ = max(above) if above else top
        if lo_ <= top + 0.3 * mh and not [w for w in body if w['cy'] < s - 0.1 * mh]:
            continue   # the page's first entry starts at the top: no continuation row
        near = [h for h in drawn if lo_ - 0.6 * mh <= HY(h) <= s + 0.6 * mh]
        bounds.append(min(near, key=lambda h: abs(HY(h) - s)) if near else ((lo_ + s) / 2, 0.0))
    # the last entry: a drawn rule below its text with nothing under it closes the table
    lastb = max(w['y1'] for w in body) if body else top
    closing = [h for h in drawn if HY(h) > lastb - 0.2 * mh]
    if closing: foot = HY(min(closing, key=HY))
    info['body_y'] = sorted(int(w['cy']) for w in body)[:8]; info['starts_y'] = [int(v) for v in starts]; info['bounds_y'] = [int(HY(b_)) for b_ in bounds]; info['foot'] = int(foot)
    rows = [top_rule] + bounds + [(foot, 0.0)]
    rows = [r for i, r in enumerate(rows) if i == 0 or HY(r) > HY(rows[i - 1]) + 0.5 * mh]
    ov = (book or {}).get('override')
    if ov:   # 1 Dec (grid2, Gipuzkoa): the page's grid computed outside (rules + separator model + read order numbers, gipu/grid2.py), in this
        # crop's coordinates (columns x = a + b*y, rows y = c + d*x, top .. foot): it replaces the lines found here; words are assigned as below
        edges = [tuple(e) for e in ov['cols']]; nc = len(edges) - 1; info['cols'] = nc; xl, xr = X(edges[0]), X(edges[-1])
        rows = [tuple(r) for r in ov['rows']]; top = HY(rows[0]); info['override'] = 1
    nr = len(rows) - 1; info.update(entries=nr, body_rows=nr, rows=nr, free_rows=0)
    def rowof(w):
        for r in range(nr):
            if w['cy'] < rows[r + 1][0] + rows[r + 1][1] * w['cx']: return r
        return nr - 1
    def corner(c, r):   # column line x = a + b*y meets row line y = c' + d*x
        a, b = edges[c][0], edges[c][1]; cc, d = rows[r][0], rows[r][1]; y = (cc + d * a) / (1 - d * b); return a + b * y, y
    cells = []; head = [w for w in words if w['cy'] <= top + 0.2 * mh]
    hoff = 1 if head else 0
    if head:   # the printed column heads: one head cell per column, from the block's top to the table's top
        y_top = min(0.0, min(w['y0'] for w in head) - 2)
        for c in range(nc):
            ws = [w for w in head if colof(w) == c]; x0, x1 = X(edges[c], y_top), X(edges[c + 1], y_top); p1, p2 = corner(c + 1, 0), corner(c, 0)
            poly = [(x0, y_top), (x1, y_top), p1, p2]
            cells.append(dict(row_nums=[0], column_nums=[c], polygon=poly, words=[w['q'] for w in ws]))
    G = {}
    for w in words:
        if w['cy'] <= top + 0.2 * mh and head: continue
        G.setdefault((rowof(w), colof(w)), []).append(w['q'])
    for r in range(nr):
        for c in range(nc):
            poly = [corner(c, r), corner(c + 1, r), corner(c + 1, r + 1), corner(c, r + 1)]
            cells.append(dict(row_nums=[r + hoff], column_nums=[c], polygon=poly, words=G.get((r, c), [])))
    for c in cells:   # back to block-crop coordinates
        c['polygon'] = [(float(px) - off_x, float(py)) for px, py in c['polygon']]
        xs_ = [p[0] for p in c['polygon']]; ys_ = [p[1] for p in c['polygon']]
        c['bbox'] = [min(xs_), min(ys_), max(xs_), max(ys_)]; c['cell_text'] = ''; c['rect'] = c['bbox']
    info.update(header_rows=hoff, rule_x=[int(X(e) - off_x) for e in edges], row_y=[int(HY(r)) for r in rows], drawn=len(drawn))
    return cells, info
