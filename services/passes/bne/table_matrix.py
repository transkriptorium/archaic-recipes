# source: archAIc printed-docs pipeline, runners/bne/table_matrix.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""22 Nov (Vicent): table grid as a straight-line MATRIX FIT (replaces the baseline-polyline grid). venv: qwen_vllm (cv2, numpy).
Frame = the PP-DocLayout table block (the crop). In the frame:
 1. ink   : adaptive binarisation; one global slant (projection-profile search, +-MAX_SKEW deg); everything below works in the deskewed frame.
 2. rules : long-line morphology (closing of CLOSE_PX-pixel breaks only, then opening with a VRULE_FRAC x H / HRULE_FRAC x W kernel);
            column profile = share of the body height on a vertical rule; peaks >= VRULE_MIN are explicit column separators (double rules
            within DOUBLE_FRAC x line height merge; frame edges ignored).
 3. header: the header ruler = the lowest horizontal rule (>= HRULE_MIN of the width) in the top HDR_MAX_FRAC of the frame with text above it;
            header band = frame top .. header ruler. No ruler -> no header band.
 4. columns (body): implicit separators = whitespace valleys of the body's CONTENT words (letters/digits; leader dots, punctuation and dittos
            are not content; a word with glued leaders counts up to its letters) covered in <= COVER_TOL of the body rows and >= MIN_GAP_FRAC x
            line height wide, with content on both sides. Explicit rules win: a valley holding a rule uses the rule. Columns come from the
            rules when the table has them (+ valleys >= STRONG_GAP_FRAC wide); otherwise from the valleys, with Qwen's count (crop + line
            boxes) as a PRIOR: valleys narrower than STRONG_GAP_FRAC are dropped (weakest first) down to Qwen's count, or added (>= WEAK_GAP_FRAC,
            widest first) up to it; strong valleys always stay, so image evidence overrides Qwen. Disagreement is reported.
 5. rows  : straight horizontal separators through the y-valleys of the content words (boxes shrunk by ROW_SHRINK top and bottom), never
            through a word. Rows -> entries: key columns = the first column if filled in >= KEY_FILL of the rows, else the leading run of numeric
            columns (>= KEY_NUM_FRAC numeric). A key entry starts a group; inside a group a column with one entry (or a key column) is ONE cell
            spanning the group; a column with several entries keeps them, a line that continues the one above (above ends with a hyphen or
            without . : ; or a number, or this line is indented >= CONT_INDENT_FRAC x line height) joins it. Without key columns: one row = one
            group, orphan continuation lines join the cell above.
 6. header cells: header words grouped into phrases (gap < WORD_GAP_FRAC x line height); a phrase crossing a separator by >= SPAN_MIN_FRAC x
            line height on both sides is a group label -> a span over those columns (header row 0); the other header words of a column form
            ONE cell (header row 1, or rows 0-1 when no label is above it).
 7. a body phrase that crosses separators (section titles, "Totales") becomes a span over the columns it covers in its row.
Fit quality per table: rule_iou = mean share of each column separator's body length lying on rule pixels (explicit evidence), ink_cut = share
of separator pixels (column + row) on non-rule ink (should be ~0), words_cut = content words overlapping >= 2 cells (should be 0).
Library: build(crop, lines, W, H, qwen_k=None) -> (cells, info) in crop coordinates, cells as table_grid (row_nums, column_nums, polygon, bbox, words)."""
import re, math, collections, os
import numpy as np, cv2
DEBUG = {}

P = dict(MAX_SKEW=2.0, SKEW_STEP=0.1, CLOSE_PX=3, VRULE_FRAC=0.05, VRULE_MIN_LH=2.5, HRULE_FRAC=0.06, VRULE_MIN=0.25, HRULE_MIN=0.15, DOUBLE_FRAC=1.0,
         EDGE_FRAC=0.015, EDGE_LH=1.0, ROW_TAIL_FRAC=0.3, EMPTY_GAP=3.0, PITCH_MAX_LH=2.5, WBOX_INK=0, SEAM_BIN_C=5, COL_ROW_DEV=0.45, SEAM_STEP=3, SEAM_DEV=0.5, SEAM_STEP_COST=0.3, VRULE_WEAK=0.10, HDR_MAX_FRAC=0.45, COVER_TOL=0.08, MIN_GAP_FRAC=0.8, STRONG_GAP_FRAC=2.0, WEAK_GAP_FRAC=0.4, ROW_SHRINK=0.18,
         KEY_FILL=0.5, KEY_COFILL=0.8, KEY_SPARSE=0.6, GROUP_GAP_FRAC=1.5, DUP_FRAC=1.0, CONTENT_MIN_ROWS=2, SLANT_SPAN=0.2, SLANT_MIN_LINES=5, ROW_TOL=0.5, ROW_PITCH_FRAC=0.45, ROW_INK_REL=0.15, KEY_NUM_FRAC=0.6, CONT_INDENT_FRAC=0.5, WORD_GAP_FRAC=0.6, SPAN_MIN_FRAC=0.3, BIN_BLOCK_FRAC=1.5, BIN_C=12, CURVE_MIN=0.15, DW_DEG_X=3, DW_DEG_Y=2, DW_STEP_FRAC=0.02, DW_MAX_LH=3.0, PANEL_RULE=0.6, PANEL_MID=(0.3, 0.7), PANEL_ALIGN=0.85, PANEL_HEAD_FRAC=0.2, PANEL_HEAD_REP=0.5, PANEL_ALPHA=0.5, ENTRY_NUMBERS=0, ENTRY_BLOB_H=0.35, FREE_SEPS=3, SLIVER_LH=1.5, DOUBLE_MAX_PX=25, DRIFT_LAMBDA=0.3, HDR_NUM_MAX=0.1, SEAM_MAXSTEP=4, HDR_GAP_LH=6.0, GUTTER_MAX_LH=4.0, QWEN_DROP_MAX=0.95, NUM_GAP_FRAC=0.25, NUM_GAP_SHARE=0.8, SNAP_LH=0.6, NUMCOL_FILL=0.2, HDR_STRONG=0.7, DRIFT_STRIP_LH=2.0, DRIFT_WIN_ROWS=8, DRIFT_MAX_PITCH=0.35, DRIFT_MIN_LH=0.5, DRIFT_SHARP=1.02, DW_MODE='chain', CHAIN_MAX_PITCH=0.5, CHAIN_TILT_MIN=3, CHAIN_NSUB=1, DW_GAIN=0.7, DW_LINES=1, DW_LINE_MIN_LH=1.5, DW_BL_PTS=2, LAT_H=0.5, LAT_V=0.3, LAT_MERGE=1.0, LAT_MIN_H=4, LAT_MIN_V=3, LAT_CV=0.35, PANEL_SIM=0.5, SLANT_SPLIT=1.0)
LEADER = re.compile(r'^[.·•∙…_\-–—,:;\s]+$'); DITTO = re.compile(r'^([“”"„〃\'`´,]+|id\.?|idem\.?|ídem\.?|»+|«+)$', re.I)
BOOK = None   # 27 Nov (Gipuzkoa): the page's book template {k, seps: fractions of the body word extent}, set per page by table_pass; None = off (BNE)
TPL_WIN = float(os.environ.get('TM_TPL_WIN', '0.03'))   # search window around a template separator, as a fraction of the body width
B_TOL = float(os.environ.get('TM_TPL_BTOL', '0.06'))   # 28 Nov: the template's scale on a page may differ this much from the book's px scale
NUMW = {'uno', 'una', 'dos', 'tres', 'cuatro', 'cinco', 'seis', 'siete', 'ocho', 'nueve', 'diez', 'once', 'doce', 'trece', 'catorce', 'quince', 'dieciseis', 'diecisiete',
        'dieciocho', 'diecinueve', 'veinte', 'treinta', 'cuarenta', 'cincuenta', 'sesenta', 'setenta', 'ochenta', 'noventa', 'cien', 'ciento', 'doscientos', 'trescientos',
        'cuatrocientos', 'quinientos', 'seiscientos', 'setecientos', 'ochocientos', 'novecientos', 'mil', 'dieci', 'veinti'}
CLOSING = re.compile(r'no habiendo|habiendo protocoliz|protocolizado otr|no he autorizado|certifico|^\s*certifica|doy fe|signo y firmo|firmo y signo|de que certifico|que certifico|lo signo|en testimonio de verdad', re.I)
HEADW = re.compile(r'^(n[uú]m(ero)?|orden|lugar|d[ií]a|nombres|apellidos|otorgantes|testigos|clase|escritura|documento|otorgado|protocolado)[.,:]?$', re.I)   # 28 Nov: printed column heads (Gipuzkoa forms)
NUMW_PREF = ('veinti', 'dieci', 'docientos', 'doscient', 'trescient', 'cuatrocient', 'seiscient', 'setecient', 'ochocient', 'novecient', 'quinient')
HUNDREDS = {'ciento', 'doscientos', 'docientos', 'trescientos', 'cuatrocientos', 'quinientos', 'seiscientos', 'setecientos', 'ochocientos', 'novecientos', 'mil'}
TRAIL = re.compile(r'([.·•∙…_]{2,}[.·•∙…_\s]*)$'); NUM = re.compile(r'^[\d\s.,:;\-–/()°ºª\'’¼½¾⅓⅔⅛]+$')


def is_content(t): return bool(t) and not LEADER.match(t) and not DITTO.match(t) and any(ch.isalnum() for ch in t)


def _cbox(t, b):
    m = TRAIL.search(t or '')
    if not m or m.start() == 0: return list(b)
    return [b[0], b[1], b[0] + (b[2] - b[0]) * m.start() / max(1, len(t)), b[3]]


def _runs(mask):   # [(start, end_exclusive)] of True runs
    m = np.concatenate([[False], mask, [False]]).astype(np.int8); d = np.diff(m); s = np.where(d == 1)[0]; e = np.where(d == -1)[0]
    return list(zip(s.tolist(), e.tolist()))


def _slant(ink):   # one global slant: projection-profile sharpness on a downscaled ink image
    H, W = ink.shape; sc = min(1.0, 800.0 / max(W, H)); small = cv2.resize(ink, (max(1, int(W * sc)), max(1, int(H * sc))), interpolation=cv2.INTER_AREA).astype(np.float32)
    best = (0.0, -1.0)
    for a in np.arange(-P['MAX_SKEW'], P['MAX_SKEW'] + 1e-9, P['SKEW_STEP']):
        M = cv2.getRotationMatrix2D((small.shape[1] / 2, small.shape[0] / 2), float(a), 1.0)
        r = cv2.warpAffine(small, M, (small.shape[1], small.shape[0]), flags=cv2.INTER_NEAREST); pr = r.sum(axis=1); v = float((pr * pr).sum())
        if v > best[1]: best = (float(a), v)
    return best[0]


def _rule_slant(ink):
    """28 Nov (Gipuzkoa book template only): the slant of the printed vertical rules -- long near-vertical Hough segments (>= 20% of the height,
    within 6 deg of vertical), length-weighted median angle, sign chosen by which rotation makes them vertical. None without such segments."""
    H, W = ink.shape; sc = min(1.0, 1200.0 / max(W, H)); sm = cv2.resize(ink * 255, (max(1, int(W * sc)), max(1, int(H * sc))), interpolation=cv2.INTER_AREA)
    sm = (sm > 60).astype(np.uint8) * 255; h_ = sm.shape[0]
    segs = cv2.HoughLinesP(sm, 1, np.pi / 720, threshold=max(20, int(0.12 * h_)), minLineLength=int(0.2 * h_), maxLineGap=max(2, int(0.01 * h_)))
    if segs is None: return None
    ang = []; wt = []
    for x1, y1, x2, y2 in np.asarray(segs).reshape(-1, 4):
        dx, dy = float(x2 - x1), float(y2 - y1)
        if dy < 0: dx, dy = -dx, -dy
        if dy <= 0 or abs(dx) > math.tan(math.radians(6)) * dy: continue
        ang.append(math.degrees(math.atan2(dx, dy))); wt.append(math.hypot(dx, dy))
    if len(ang) < 2: return None
    o_ = np.argsort(ang); cw = np.cumsum(np.array(wt)[o_]); a = float(np.array(ang)[o_][int(np.searchsorted(cw, cw[-1] / 2))])
    best = None
    for cand in (a, -a):
        M = cv2.getRotationMatrix2D((W / 2, H / 2), cand, 1.0); v = M[:, :2] @ np.array([math.sin(math.radians(a)), math.cos(math.radians(a))])
        if best is None or abs(v[0]) < best[1]: best = (cand, abs(v[0]))
    return max(-P['MAX_SKEW'] * 2, min(P['MAX_SKEW'] * 2, best[0]))


def _slant_words(lines, W, H):
    """slant from the text itself: median slope of word-centre lines (lines with >= 3 words spanning >= SLANT_SPAN of the width); the sign
    is chosen by checking which rotation flattens them. None if fewer than SLANT_MIN_LINES lines qualify."""
    sl = []; hs_ = sorted(l['box'][3] - l['box'][1] for l in lines) or [10]; mh_ = max(6.0, float(hs_[len(hs_) // 2]))
    for pts in _row_points(lines, mh_):   # printed ROWS (table lines are one cell each), not single lines
        xs_ = np.array([p_[0] for p_ in pts]); ys_ = np.array([p_[1] for p_ in pts], dtype=np.float64)
        if len(pts) < 3 or xs_.max() - xs_.min() < P['SLANT_SPAN'] * W: continue
        sl.append(float(np.polyfit(xs_, ys_, 1)[0]))
    if len(sl) < P['SLANT_MIN_LINES']: return None
    m = float(np.median(sl)); a = math.degrees(math.atan(m))
    best = None
    for cand in (a, -a):
        M = cv2.getRotationMatrix2D((W / 2, H / 2), cand, 1.0); p0 = M @ np.array([0, 0, 1.0]); p1 = M @ np.array([1000.0, 1000 * m, 1.0])
        res = abs((p1[1] - p0[1]) / max(1e-6, p1[0] - p0[0]))
        if best is None or res < best[1]: best = (cand, res)
    return max(-P['MAX_SKEW'], min(P['MAX_SKEW'], best[0]))


def _lattice(hr, vr, mh, W, H):
    """23 Nov (Vicent): a printed RULE LATTICE is the grid. Horizontal rule rows = runs of the long-line profile >= LAT_H of the width,
    vertical rule columns = runs >= LAT_V of the height; rules closer than LAT_MERGE x line height are one (double bars between two squares).
    A lattice = >= LAT_MIN_H horizontal and >= LAT_MIN_V vertical rules whose band heights are consistent (coefficient of variation <= LAT_CV).
    Returns (ys, xs) rule positions (outer ones included) or None."""
    def lines_(prof, thr):
        out = []
        for s_, e_ in _runs(prof >= thr):
            c_ = (s_ + e_ - 1) / 2
            if out and c_ - out[-1][1] <= P['LAT_MERGE'] * mh: out[-1][1] = c_
            else: out.append([c_, c_])
        return [(a_ + b_) / 2 for a_, b_ in out]
    ys = lines_(hr.mean(axis=1), P['LAT_H']); xs = lines_(vr.mean(axis=0), P['LAT_V'])
    if len(ys) < P['LAT_MIN_H'] or len(xs) < P['LAT_MIN_V']: return None
    bh = np.diff(ys); bw = np.diff(xs)
    if bh.min() < 1.2 * mh or bw.min() < 1.2 * mh: return None
    if float(bh.std() / bh.mean()) > P['LAT_CV'] or float(bw.std() / bw.mean()) > P['LAT_CV']: return None
    return ys, xs


def _lattice_cells(words, ys, xs, W, H, mh):
    """cells of a lattice: every square one cell (empty squares too), no spans; a word goes to the square holding its centre; text outside the
    outer rules (rare) gets an extra band (one cell over the full width)."""
    ys = list(ys); xs = list(xs)
    ent = [w for w in words if (w.get('text') or '').strip()]
    if any((w['_b'][1] + w['_b'][3]) / 2 < ys[0] for w in ent): ys = [0.0] + ys
    if any((w['_b'][1] + w['_b'][3]) / 2 > ys[-1] for w in ent): ys = ys + [float(H)]
    if any((w['_b'][0] + w['_b'][2]) / 2 < xs[0] for w in ent): xs = [0.0] + xs
    if any((w['_b'][0] + w['_b'][2]) / 2 > xs[-1] for w in ent): xs = xs + [float(W)]
    nr, nc = len(ys) - 1, len(xs) - 1; G = {}
    for w in words:
        r_ = max(0, min(nr - 1, int(np.searchsorted(ys, (w['_b'][1] + w['_b'][3]) / 2, side='right')) - 1))
        c_ = max(0, min(nc - 1, int(np.searchsorted(xs, (w['_b'][0] + w['_b'][2]) / 2, side='right')) - 1))
        G.setdefault((r_, c_), []).append(w)
    return ys, xs, G


def is_entry(t): return bool(t) and not LEADER.match(t) and (any(ch.isalnum() for ch in t) or bool(DITTO.match(t)))


def _build_one(crop, lines, W, H, qwen_k=None, straight=False):
    info = dict(method='matrix'); words = [dict(w, line_i=i) for i, l in enumerate(lines) for w in (l.get('words') or [])]
    if not words: return None, dict(info, note='no words')
    hs = sorted(l['box'][3] - l['box'][1] for l in lines); mh = max(6.0, float(hs[len(hs) // 2]))
    g = np.asarray(crop.convert('L'))
    blk = max(15, int(P['BIN_BLOCK_FRAC'] * mh) | 1)
    ink = (cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, blk, P['BIN_C']) > 0).astype(np.uint8)
    # slant: projection-profile sharpness on a downscaled ink image
    ang_w = None if straight else _slant_words(lines, W, H); ang = 0.0 if straight else (ang_w if ang_w is not None else _slant(ink)); info['slant_deg'] = round(ang, 2); info['slant_src'] = 'dewarped' if straight else ('text lines' if ang_w is not None else 'ink profile')
    if globals().get('BOOK') and not straight:   # 28 Nov (Gipuzkoa): a ruled form's slant is its printed rules' (handwriting lines drift; a missed slant loses every rule)
        ar_ = _rule_slant(ink)
        if ar_ is not None: info['slant_text'] = round(ang, 2); ang = ar_; info['slant_deg'] = round(ang, 2); info['slant_src'] = 'rules'
    M = cv2.getRotationMatrix2D((W / 2, H / 2), ang, 1.0); Mi = cv2.invertAffineTransform(M)
    ink = cv2.warpAffine(ink, M, (W, H), flags=cv2.INTER_NEAREST)
    def tb(b):   # box -> deskewed bbox
        pts = np.array([[b[0], b[1], 1], [b[2], b[1], 1], [b[2], b[3], 1], [b[0], b[3], 1]], dtype=np.float64) @ M.T
        return [float(pts[:, 0].min()), float(pts[:, 1].min()), float(pts[:, 0].max()), float(pts[:, 1].max())]
    for w in words: w['_b'] = tb(w['box']); w['_c'] = tb(_cbox(w.get('text'), w['box'])); w['_content'] = is_content(w.get('text') or ''); w['_entry'] = is_entry(w.get('text') or '')
    # rules
    cl = max(1, int(P['CLOSE_PX']))   # printed rules are solid: only tiny breaks are closed (a wider closing turns text lines and leader dots into 'rules')
    vk = cv2.morphologyEx(ink, cv2.MORPH_CLOSE, np.ones((cl, 1), np.uint8)); vr = cv2.morphologyEx(vk, cv2.MORPH_OPEN, np.ones((max(int(P['VRULE_MIN_LH'] * mh), int(P['VRULE_FRAC'] * H)), 1), np.uint8))
    hk = cv2.morphologyEx(ink, cv2.MORPH_CLOSE, np.ones((1, cl), np.uint8)); hr = cv2.morphologyEx(hk, cv2.MORPH_OPEN, np.ones((1, max(3, int(P['HRULE_FRAC'] * W))), np.uint8))
    rules = np.maximum(vr, hr); text_ink = ink * (1 - cv2.dilate(rules, np.ones((3, 3), np.uint8)))
    lat = _lattice(hr, vr, mh, W, H)
    if lat is not None:   # the ruling IS the grid: text positions only choose the square
        lys, lxs, LG = _lattice_cells(words, lat[0], lat[1], W, H, mh)
        out = []
        for r_ in range(len(lys) - 1):
            for c_ in range(len(lxs) - 1):
                mb = float(np.median(np.diff(lat[0]))); bh_ = lys[r_ + 1] - lys[r_]
                ext = (r_ == 0 and lys[0] == 0.0 and lat[0][0] > 0) or (r_ == len(lys) - 2 and lys[-1] == float(H) and lat[0][-1] < H)
                full = ext and not (0.6 * mb <= bh_ <= 1.4 * mb)   # a band beyond the outer rule: a lattice row when it has the lattice's height (rule cut off by the frame), else one full-width cell
                if full and c_ > 0: continue
                cc = (0, len(lxs) - 2) if full else (c_, c_); ws = [w for c2 in range(cc[0], cc[1] + 1) for w in LG.get((r_, c2), [])] if full else LG.get((r_, c_), [])
                if not ws and not full:   # an empty square must be a printed square (a stepped board leaves its corners unruled): its edges on rules
                    x0e, x1e, y0e, y1e = int(lxs[c_]), int(lxs[c_ + 1]), int(lys[r_]), int(lys[r_ + 1]); rr_ = cv2.dilate(rules, np.ones((7, 7), np.uint8))
                    ed = [rr_[max(0, min(H - 1, y_)), x0e:x1e].mean() for y_ in (y0e, y1e)] + [rr_[y0e:y1e, max(0, min(W - 1, x_))].mean() for x_ in (x0e, x1e)]
                    if float(np.mean(ed)) < 0.6: continue
                pts = np.array([[lxs[cc[0]], lys[r_], 1], [lxs[cc[1] + 1], lys[r_], 1], [lxs[cc[1] + 1], lys[r_ + 1], 1], [lxs[cc[0]], lys[r_ + 1], 1]], dtype=np.float64) @ Mi.T
                poly = [[round(float(a_), 1), round(float(b_), 1)] for a_, b_ in pts]; px = [p_[0] for p_ in poly]; py = [p_[1] for p_ in poly]
                out.append(dict(row_nums=[r_], column_nums=list(range(cc[0], cc[1] + 1)), polygon=poly, bbox=[min(px), min(py), max(px), max(py)], cell_text='',
                                words=[w['_orig'] if '_orig' in w else {k: v for k, v in w.items() if not k.startswith('_') and k != 'line_i'} for w in ws], _rect=None))
        info.update(lattice=[len(lat[0]), len(lat[1])], cols=len(lxs) - 1, rows=len(lys) - 1, body_rows=len(lys) - 1, header_rows=0, col_source='lattice', key_cols=[], words=sum(1 for w in words if w['_content']),
                    words_cut=0, cont_merged=0, groups=0, body_spans=0, words_crossing_separator=0, header_spans=0, rule_iou=1.0, ink_cut=0.0, qwen_k=qwen_k, qwen_agrees=(qwen_k == len(lxs) - 1) if qwen_k else None, rows_touching=0, orphan_body_rows=0)
        return out, info
    # header ruler
    hprof = hr.mean(axis=1); cand = [int((s + e) / 2) for s, e in _runs(hprof >= P['HRULE_MIN']) if (s + e) / 2 > 0.02 * H and (s + e) / 2 < P['HDR_MAX_FRAC'] * H]
    cand = [y for y in cand if any(w['_content'] and w['_b'][3] <= y for w in words)]
    def _numfrac(y):   # 23 Nov: a header holds labels, not the body's numbers -- a 'rule' with rows of numbers above it is not the header ruler
        ab = [w for w in words if w['_content'] and w['_b'][3] <= y]; return sum(1 for w in ab if NUM.match((w.get('text') or '').strip())) / max(1, len(ab))
    cand = [y for y in cand if _numfrac(y) <= P['HDR_NUM_MAX']]
    if P['ENTRY_NUMBERS']:   # 24 Nov (a remote host v4): an entry number (digits in the left 15% of the frame) above a rule means the rule is below the first entry
        cand = [y for y in cand if not any(w['_content'] and w['_b'][3] <= y and (w['_c'][0] + w['_c'][2]) / 2 < 0.15 * W and re.match(r'^\d{1,4}[.,]?$', (w.get('text') or '').strip()) for w in words)]
    if cand:   # 23 Nov: the header ruler is a STRONG rule (>= HDR_STRONG x the strongest candidate): faint long strokes in the rows are not it
        smax = max(float(hprof[int(y_)]) for y_ in cand); cand = [y_ for y_ in cand if float(hprof[int(y_)]) >= P['HDR_STRONG'] * smax]
    hdr_y = max(cand) if cand else 0; info['header_ruler'] = bool(cand)
    if globals().get('BOOK') and P['ENTRY_NUMBERS']:   # 28 Nov (Gipuzkoa book template): the header ends at the first rule under the printed column heads
        hw_ = [w for w in words if HEADW.match((w.get('text') or '').strip()) and w['_b'][3] < 0.5 * H]
        if len(hw_) >= 2:   # the printed heads are one band at the top (head words further down are body text: 'escritura de ...')
            t0_ = min(w['_b'][1] for w in hw_); hw_ = [w for w in hw_ if w['_b'][1] <= t0_ + 3.5 * mh]
        if len(hw_) >= 2:
            hb_ = max(w['_b'][3] for w in hw_); ry_ = [(s_ + e_) / 2 for s_, e_ in _runs(hprof >= P['HRULE_MIN']) if hb_ - 0.2 * mh <= (s_ + e_) / 2 <= hb_ + 1.5 * mh]
            info['header_heads'] = [round(hb_), hdr_y]; hdr_y = min(ry_) if ry_ else hb_ + 0.1 * mh; info['header_ruler'] = bool(ry_)
    info['hdr_cands'] = [(int(y_), round(float(hprof[int(y_)]), 2)) for y_ in cand]; info['hdr_runs'] = [(int(s_), int(e_), round(float(hprof[s_:e_].max()), 2)) for s_, e_ in _runs(hprof >= P['HRULE_MIN'])]
    body = [w for w in words if (w['_b'][1] + w['_b'][3]) / 2 > hdr_y]; head = [w for w in words if (w['_b'][1] + w['_b'][3]) / 2 <= hdr_y]
    bc = [w for w in body if w['_content']]
    if not bc: return None, dict(info, note='no body content')
    by0 = int(max(hdr_y, min(w['_b'][1] for w in body))); by1 = int(min(H, max(w['_b'][3] for w in body if w['_content']) if any(w['_content'] for w in body) else max(w['_b'][3] for w in body)))
    # rows (body): y-valleys of the shrunk content boxes
    ycov = np.zeros(H + 1, np.int32)
    for w in bc:
        b = w['_b']; s_ = P['ROW_SHRINK'] * (b[3] - b[1]); ycov[int(b[1] + s_):int(math.ceil(b[3] - s_)) + 1] += 1
    # rows: cluster the text-LINE centres of the body (deskewed) -- a new row when the next centre is > ROW_TOL x line height below the
    # running cluster; the separator between two clusters is the y in between that crosses the fewest content-word boxes (0 = clean)
    fcov = np.zeros(H + 1, np.int32)
    for w in bc:
        b = w['_b']; fcov[int(b[1]):int(math.ceil(b[3])) + 1] += 1
    wbox = np.zeros((H + 1, W + 1), np.uint8)   # word cores (10% trimmed top/bottom): faint grey print the binarisation misses still counts as ink
    for w in bc:
        b_ = w['_c']; t_ = 0.1 * (b_[3] - b_[1]); wbox[int(b_[1] + t_):int(math.ceil(b_[3] - t_)) + 1, max(0, int(b_[0])):min(W, int(math.ceil(b_[2]))) + 1] = 1
    if P['WBOX_INK']: text_ink = np.maximum(text_ink, wbox[:H, :W])
    rink = np.convolve(text_ink[:, :].sum(axis=1).astype(np.float64), np.ones(3) / 3, mode='same')   # text ink per pixel row (rules excluded)
    lc = sorted({li: None for li in (w['line_i'] for w in body if w['_entry'])})   # rows come from lines with entries: a line of leader dots alone (PERO often splits it off) is not a row
    cen = sorted(((np.mean([w['_b'][1] for w in body if w['line_i'] == li]) + np.mean([w['_b'][3] for w in body if w['line_i'] == li])) / 2) for li in lc)
    line_ink = float(np.median([rink[int(min(H - 1, max(0, y)))] for y in cen])) if cen else 1.0
    pitch = min(_pitch([l for i_, l in enumerate(lines) if i_ in set(lc)] or lines, mh), P['PITCH_MAX_LH'] * mh)   # 23 Nov: pitch from vertically stacked lines (sorted centres across columns gave a fraction of it)   # a near-empty panel must not take its one big gap as the pitch
    tol = max(0.25 * mh, min(P['ROW_TOL'] * mh, P['ROW_PITCH_FRAC'] * pitch)); info['row_pitch'] = round(pitch, 1)   # tight leading: a fraction of the line pitch
    cl_ = []
    for y in cen:   # 23 Nov: against the cluster's MEDIAN, not its last member (with many columns and a little drift, centres chained rows together)
        if cl_ and y - float(np.median(cl_[-1])) <= tol: cl_[-1].append(y)
        else: cl_.append([y])
    ysep = []; empty_bands = []
    for a_, b_ in zip(cl_, cl_[1:]):
        y0, y1 = int(max(a_)), int(min(b_))
        if y1 <= y0 + 1: ysep.append((y0 + y1) / 2); continue
        if y1 - y0 > P['EMPTY_GAP'] * pitch:   # a long empty stretch (half-empty panel): no rows there -- one line under the upper row, one over the lower
            ysep += [y0 + 0.5 * pitch, y1 - 0.5 * pitch]; empty_bands.append(len(ysep) - 1); continue
        seg = rink[y0:y1 + 1]; mn = seg.min(); idx = np.where(seg <= mn + 0)[0]   # the whitest pixel row between the two line clusters
        ysep.append(float(y0 + (idx[0] + idx[-1]) / 2))
    ys = [float(hdr_y if hdr_y else min(0.0, min(w['_b'][1] for w in words) - 1))] + ysep + [max(float(min(H, by1 + P['ROW_TAIL_FRAC'] * mh)), max(w['_b'][3] for w in body) + 1)]   # rows exist only where text clusters exist: no row below the last one
    nr = len(ys) - 1
    rowof = lambda y: max(0, min(nr - 1, int(np.searchsorted(ys, y, side='right')) - 1))
    # columns (body): rule peaks + whitespace valleys of the content words
    vrx = cv2.dilate(vr, np.ones((1, 7), np.uint8))   # +-3 px: rules are not perfectly vertical after one global slant (facing pages)
    vprof = vrx[by0:by1 + 1].mean(axis=0) if by1 > by0 else vrx.mean(axis=0)
    edge = max(P['EDGE_FRAC'] * W, P['EDGE_LH'] * mh); dbl = min(P['DOUBLE_FRAC'] * mh, P['DOUBLE_MAX_PX']) if P['ENTRY_NUMBERS'] else P['DOUBLE_FRAC'] * mh   # 24 Nov: handwriting has tall lines -- a narrow ruled column ('Día') is not a double rule   # a rule within a line height of the frame edge is the frame (double rule at a gutter)
    peaks = [((s + e) / 2, float(vprof[s:e].max())) for s, e in _runs(vprof >= P['VRULE_MIN']) if edge < (s + e) / 2 < W - edge]
    merged = []
    for x, v in peaks:
        if merged and x - merged[-1][0] <= dbl: merged[-1] = ((merged[-1][0] + x) / 2, max(merged[-1][1], v))
        else: merged.append((x, v))
    be = [w for w in body if w['_entry']]
    rows_with = max(1, len({rowof((w['_b'][1] + w['_b'][3]) / 2) for w in be}))
    xcov = np.zeros(W + 1, np.float64)
    for r_ in range(nr):
        m_ = np.zeros(W + 1, bool)
        for w in be:   # entries (content + ditto marks: a column of "Idem" / quotes is a column); leader dots are not
            if rowof((w['_b'][1] + w['_b'][3]) / 2) == r_: m_[max(0, int(w['_c'][0])):min(W, int(math.ceil(w['_c'][2]))) + 1] = True
        xcov += m_
    xcov /= rows_with
    lo = max(0.0, min(w['_c'][0] for w in be)); hi = min(float(W), max(w['_c'][2] for w in be))
    valleys = []; cink = text_ink.sum(axis=0).astype(np.float64)
    for s, e in _runs(xcov <= P['COVER_TOL']):
        if s <= lo or e >= hi: continue
        rr = [x for x, _ in merged if s <= x <= e]; wk = float(vprof[s:e].max()) if e > s else 0.0
        if rr: xv = rr[0]
        elif wk >= P['VRULE_WEAK']: xv = s + int(np.argmax(vprof[s:e]))
        else:   # implicit separator: the whitest x of the valley over the WHOLE frame (header text included), centre on ties
            seg = cink[s:e]; mn_ = seg.min(); rr_ = max(_runs(seg <= mn_), key=lambda r: r[1] - r[0]); xv = s + (rr_[0] + rr_[1] - 1) / 2   # 23 Nov: the centre of the longest white run (not of all white columns: that can land on a header word)
        # 23 Nov: a narrow gap between two NUMBER columns (ducados | granos) is a column gap: numbers have no inner spaces
        lw_ = [w for w in be if s - 3 * mh <= w['_c'][2] <= s + 1]; rw_ = [w for w in be if e - 1 <= w['_c'][0] <= e + 3 * mh]
        isnum = lambda ws_: len(ws_) >= 3 and sum(1 for w in ws_ if NUM.match((w.get('text') or '').strip()) or DITTO.match((w.get('text') or '').strip())) >= P['NUM_GAP_SHARE'] * len(ws_)
        valleys.append(dict(x=xv, w=(e - s) / mh, rule=bool(rr), weak=wk >= P['VRULE_WEAK'], num=(e - s) / mh >= P['NUM_GAP_FRAC'] and isnum(lw_) and isnum(rw_)))
    rule_x = [x for x, _ in merged]
    info['valleys'] = [(int(v['x']), round(v['w'], 2), v['rule'], v['num']) for v in valleys]; info['rule_x'] = [int(x_) for x_ in rule_x]; info['xcov_lohi'] = (int(lo), int(hi))
    # with rules: strong whitespace valleys, and valleys holding a broken / faint rule (>= VRULE_WEAK of the body height), also separate columns
    strong = [v for v in valleys if not v['rule'] and (v['w'] >= P['STRONG_GAP_FRAC'] or (v['weak'] and v['w'] >= P['MIN_GAP_FRAC']))]
    # 27-28 Nov (Vicent, Gipuzkoa): a pre-printed book has one column grid. BOOK (set per page by table_pass, None = off, BNE never sets it) holds the
    # book's column count k and its k-1 separators as fractions of the body's word extent [lo, hi]. The template is mapped onto the page by the
    # affine x = a + b * f that puts most template separators on found printed rules (pairs of rules fix a and b; the page's own extent is the
    # fallback); each template separator then takes the found rule beside it (within +-TPL_WIN of the body width) or, without one, the whitest x
    # (fewest words, then least ink) in that window. Found rules the template does not have are dropped (a book has no other columns); template
    # separators outside the page's words (a column cut off at the image edge) are left out.
    BK = globals().get('BOOK'); TPL = (BK or {}).get('seps')
    if TPL and hi > lo:
        span = hi - lo; win = TPL_WIN * span; T_ = [float(f_) for f_ in TPL]; RX_ = sorted(rule_x)
        def _fit(a_, b_):
            n_ = 0; res_ = 0.0
            for f_ in T_:
                d_ = min([abs(a_ + b_ * f_ - r_) for r_ in RX_] or [1e9])
                if d_ <= win: n_ += 1; res_ += d_
            return n_, res_
        b0 = float(BK.get('b_px') or 0) or None   # the book's scale in px (its scans share one resolution): the fit's scale stays within +-B_TOL of it
        # 30 Nov (GPAH33847 001000r): with one column written, the words span a quarter of the table; a scale tied to that span cannot reach the
        # printed rules, so 2 of 5 were dropped. Without the book's px scale the fit may stretch to the table block's width (more rules matched wins).
        bb = (1 - B_TOL) * b0 if b0 else 0.85 * span, (1 + B_TOL) * b0 if b0 else max(1.2 * span, 1.05 * W)
        best = (*_fit(lo, b0 or span), lo, b0 or span)
        for i_ in range(len(RX_)):
            for p_ in range(len(T_)):
                a_ = RX_[i_] - (b0 or span) * T_[p_]
                if abs(a_ - lo) <= 0.2 * span:
                    n_, r_ = _fit(a_, b0 or span)
                    if (n_, -r_) > (best[0], -best[1]): best = (n_, r_, a_, b0 or span)
                for j_ in range(i_ + 1, len(RX_)):
                    for q_ in range(p_ + 1, len(T_)):
                        b_ = (RX_[j_] - RX_[i_]) / (T_[q_] - T_[p_])
                        if not bb[0] <= b_ <= bb[1]: continue
                        a_ = RX_[i_] - b_ * T_[p_]; n_, r_ = _fit(a_, b_)
                        if (n_, -r_) > (best[0], -best[1]): best = (n_, r_, a_, b_)
        a_, b_ = best[2], best[3]; win = TPL_WIN * b_; tpl_x = []; info['tpl_skipped'] = [0, 0]
        for f_ in T_:
            e_ = a_ + b_ * f_
            if e_ < max(0.3 * mh, 0.4 * b_ * T_[0]): info['tpl_skipped'][0] += 1; continue   # under half the first column inside the frame: not on the page
            if W - e_ < max(0.3 * mh, 0.4 * b_ * (1 - T_[-1])): info['tpl_skipped'][1] += 1; continue
            near = [r_ for r_ in RX_ if abs(r_ - e_) <= win]
            if near: tpl_x.append(min(near, key=lambda r_: abs(r_ - e_))); continue
            lo_, hi_ = int(max(0, e_ - win)), int(min(W - 1, e_ + win))
            if hi_ <= lo_: continue
            tpl_x.append(lo_ + int(np.argmin(xcov[lo_:hi_ + 1] * 1e6 + cink[lo_:hi_ + 1])))
        info.update(tpl_fit=[best[0], round(a_, 1), round(b_ / span, 3)], tpl_added=sum(1 for x_ in tpl_x if x_ not in RX_), tpl_dropped=sum(1 for r_ in RX_ if r_ not in tpl_x))
        rule_x = sorted(set(tpl_x)); seps = list(rule_x); src = 'book_template'
    elif rule_x:
        seps = sorted(set(rule_x + [v['x'] for v in strong])); src = 'rules'
    else:
        base = [v for v in valleys if v['w'] >= P['MIN_GAP_FRAC'] or v['num']]; src = 'whitespace'
        if qwen_k:
            want = int(qwen_k) - 1
            if len(base) > want:
                # 23 Nov: Qwen's count may only drop valleys narrower than QWEN_DROP_MAX line heights (it said 3 for a 5-column table)
                keep = [v for v in base if v['w'] >= P['QWEN_DROP_MAX'] or v['num']]; rest = sorted([v for v in base if v['w'] < P['QWEN_DROP_MAX'] and not v['num']], key=lambda v: -v['w'])
                base = keep + rest[:max(0, want - len(keep))]; src = 'whitespace+qwen'
            elif len(base) < want:
                extra = sorted([v for v in valleys if P['WEAK_GAP_FRAC'] <= v['w'] < P['MIN_GAP_FRAC']], key=lambda v: -v['w'])
                base = base + extra[:want - len(base)]; src = 'whitespace+qwen'
        seps = sorted(v['x'] for v in base)
    dd = []   # near-duplicate separators (double rules, a rule beside its valley) closer than DUP_FRAC x line height -> one
    for x in sorted(seps):
        if dd and x - dd[-1] < (min(P['DUP_FRAC'] * mh, P['DOUBLE_MAX_PX']) if P['ENTRY_NUMBERS'] else P['DUP_FRAC'] * mh) and not (P['ENTRY_NUMBERS'] and any(abs(dd[-1] - r_) <= 4 for r_ in rule_x) and any(abs(x - r_) <= 4 for r_ in rule_x)): dd[-1] = (dd[-1] + x) / 2   # Gipuzkoa-only changes stay behind ENTRY_NUMBERS (BNE keeps round 6)   # two printed rules stay two
        else: dd.append(x)
    xs = [min(0.0, min(w['_b'][0] for w in words) - 1)] + dd + [max(float(W), max(w['_b'][2] for w in words) + 1)]   # 23 Nov: the outer borders hold every word (a word may stick out of the layout frame)
    # (A1 rule 1) a column holding entries in fewer than CONTENT_MIN_ROWS body rows (leader dots only, a stray title word) merges into its left
    # neighbour (the first column into its right one): leader dots never make a column
    while len(xs) > 2:
        cnt = [set() for _ in range(len(xs) - 1)]
        for w in be:
            if not (DITTO.match(w.get('text') or '') or any(ch.isdigit() for ch in (w.get('text') or '')) or sum(ch.isalpha() for ch in (w.get('text') or '')) >= 2): continue   # stray 1-letter OCR noise in a leader run is not content
            cx_ = (w['_c'][0] + w['_c'][2]) / 2; ci = max(0, min(len(xs) - 2, int(np.searchsorted(xs, cx_, side='right')) - 1)); cnt[ci].add(rowof((w['_b'][1] + w['_b'][3]) / 2))
        onrule = lambda x_: any(abs(x_ - r_) <= 4 for r_ in rule_x)   # a separator on a printed rule is never removed (an empty ruled column is a column)
        # 24 Nov: an empty column bounded by a printed rule is kept (the first column too: it was always dropped when empty)
        weak = [c_ for c_ in range(len(xs) - 1) if len(cnt[c_]) < P['CONTENT_MIN_ROWS'] and ((c_ > 0 and not onrule(xs[c_])) or (c_ == 0 and (not onrule(xs[1]) or not P['ENTRY_NUMBERS'])))]
        if not weak: break
        c_ = weak[0]; info.setdefault('merge_log', []).append((c_, [int(v) for v in xs], [len(x_) for x_ in cnt])); xs.pop(c_ if c_ > 0 and not onrule(xs[c_]) else c_ + 1); info['merged_empty'] = info.get('merged_empty', 0) + 1
    if P['ENTRY_NUMBERS'] and len(xs) > 3 and src != 'book_template':   # 24 Nov (a remote host fix 3): a sliver of the facing page at the frame edge (narrow, almost empty) is not a column
        for side in (0, -1):
            wcol = (xs[1] - xs[0]) if side == 0 else (xs[-1] - xs[-2]); ci = 0 if side == 0 else len(xs) - 2
            nfill = len({rowof((w['_b'][1] + w['_b'][3]) / 2) for w in be if xs[ci] <= (w['_c'][0] + w['_c'][2]) / 2 < xs[ci + 1]})
            hdr_txt = any(w['_content'] and xs[ci] <= (w['_c'][0] + w['_c'][2]) / 2 < xs[ci + 1] and w['_b'][3] <= max(0.15 * H, hdr_y + 2) for w in words)   # v6: a printed head anywhere in the header band (Folios)   # a real column has its printed head
            if wcol < 2.0 * mh and nfill <= 1 and not hdr_txt:
                xs.pop(1 if side == 0 else len(xs) - 2); info['sliver_dropped'] = info.get('sliver_dropped', 0) + 1
    seps = xs[1:-1]; nc = len(xs) - 1
    info.update(cols=nc, col_source=src, qwen_k=qwen_k, qwen_agrees=(qwen_k == nc) if qwen_k else None, rules_v=len(rule_x), mh=mh)
    colof = lambda x: max(0, min(nc - 1, int(np.searchsorted(xs, x, side='right')) - 1))
    # body grid: words -> (row, col); leaders go to their left neighbour on the line; phrases crossing separators -> spans
    G = {}
    for li in sorted({w['line_i'] for w in body}):
        lw = sorted([w for w in body if w['line_i'] == li], key=lambda w: w['_b'][0]); prev = None
        # 23 Nov: one PERO line inside one column is one text line -> one row (a tilted name must not split over two rows): the row of
        # most of its entry words' width
        lrow = {}
        for w in lw:
            if not w['_entry']: continue
            c0_ = colof((w['_c'][0] + w['_c'][2]) / 2); r0_ = rowof((w['_b'][1] + w['_b'][3]) / 2)
            lrow.setdefault(c0_, collections.Counter())[r0_] += w['_b'][2] - w['_b'][0]
        for w in lw:
            c_ = colof((w['_c'][0] + w['_c'][2]) / 2); r_ = lrow[c_].most_common(1)[0][0] if c_ in lrow else rowof((w['_b'][1] + w['_b'][3]) / 2)
            if not w['_content'] and LEADER.match(w.get('text') or '.') and prev is not None and prev[0] == r_: c_ = prev[1]
            G.setdefault((r_, c_), []).append(w); prev = (r_, c_)
    PIPE = re.compile(r'^[|¦│!lI]{1,2}$')
    for (r_, c_), ws_ in list(G.items()):   # 23 Nov (Vicent): a lone '|' on a printed rule does not make a cell, nor move a column: it joins the
        if any(w['_entry'] and not PIPE.match((w.get('text') or '').strip()) for w in ws_): continue   # nearest filled cell of its row
        pipes = [w for w in ws_ if PIPE.match((w.get('text') or '').strip())]
        if not pipes: continue
        for w in pipes:
            cx_ = (w['_b'][0] + w['_b'][2]) / 2; best = None
            for c2 in (c_ - 1, c_ + 1):
                ws2 = [q for q in G.get((r_, c2), []) if q['_entry'] and not PIPE.match((q.get('text') or '').strip())]
                if ws2:
                    d_ = min(min(abs(cx_ - q['_b'][0]), abs(cx_ - q['_b'][2])) for q in ws2)
                    if best is None or d_ < best[0]: best = (d_, c2)
            if best is not None and best[0] <= 2 * mh:
                G[(r_, c_)].remove(w); G[(r_, best[1])].append(w); info['pipes_moved'] = info.get('pipes_moved', 0) + 1
        if not G[(r_, c_)]: del G[(r_, c_)]
    # body spans for phrases that cross a separator
    bspan = {}
    for r_ in range(nr):
        ws = sorted([w for c_ in range(nc) for w in G.get((r_, c_), []) if w['_content']], key=lambda w: w['_c'][0])
        ph = []
        for w in ws:
            if ph and w['_c'][0] - ph[-1][-1]['_c'][2] < P['WORD_GAP_FRAC'] * mh: ph[-1].append(w)
            else: ph.append([w])
        for p_ in ph:
            x0, x1 = p_[0]['_c'][0], max(w['_c'][2] for w in p_); cs = [c_ for c_ in range(nc) if min(x1, xs[c_ + 1]) - max(x0, xs[c_]) > P['SPAN_MIN_FRAC'] * mh]
            if len(cs) >= 2: bspan[r_] = bspan.get(r_, []) + [(min(cs), max(cs))]
    filled = lambda r_, c_: any(w['_entry'] for w in G.get((r_, c_), []))   # an entry: text, a number or a ditto mark
    txt = lambda r_, c_: ' '.join(w.get('text') or '' for w in sorted(G.get((r_, c_), []), key=lambda w: w['_b'][0]))
    fill = [sum(1 for r_ in range(nr) if filled(r_, c_)) / max(1, nr) for c_ in range(nc)]
    numc = [(lambda f: sum(1 for r_ in f if NUM.match(txt(r_, c_).strip())) / max(1, len(f)))([r_ for r_ in range(nr) if filled(r_, c_)]) for c_ in range(nc)]
    if nc and fill[0] >= P['KEY_FILL']:   # key = the first column + every column filled exactly where it is (TEATRO + TÍTULO; not AUTORES, whose
        f0 = {r_ for r_ in range(nr) if filled(r_, 0)}; key = [0]   # continuation lines sit in rows where the first column is empty)
        for c_ in range(1, nc):
            fc = {r_ for r_ in range(nr) if filled(r_, c_)}
            if fc and fc <= f0 and len(fc) >= P['KEY_COFILL'] * len(f0): key.append(c_)
            else: break
    else:
        key = []
        for c_ in range(nc):
            if numc[c_] >= P['KEY_NUM_FRAC'] and fill[c_] > 0: key.append(c_)
            else: break
        if not key and nc and sum(1 for r_ in range(nr) if filled(r_, 0)) >= 2: key = [0]   # a sparse label column (one product per brace of values)
    info['key_cols'] = key
    left_edge = {c_: min([min(w['_c'][0] for w in G[(r_, c_)] if w['_entry']) for r_ in range(nr) if filled(r_, c_)] or [xs[c_]]) for c_ in range(nc)}
    keyrows = [r_ for r_ in range(nr) if key and any(filled(r_, k_) for k_ in key)]
    def _isnumw(t_):
        t_ = re.sub(r'[^\wáéíóúñ]', '', (t_ or '').lower()); return bool(t_) and (t_[:1].isdigit() or t_ in NUMW or t_.startswith(NUMW_PREF))
    read_starts = None; anc = None; BOOKCOL0 = bool(globals().get('BOOK')) and src == 'book_template' and not info.get('tpl_skipped', [0])[0]
    if P['ENTRY_NUMBERS'] and nc >= 2:   # anchor = the left-most column whose entries mostly start with a number (order no., else the day)
        for c_ in range(nc):
            fr = [r_ for r_ in range(nr) if filled(r_, c_) and txt(r_, c_).split() and not DITTO.match(txt(r_, c_).split()[0]) and txt(r_, c_).split()[0] not in ('"', '„', '»', 'id', 'Id', 'Id.', 'id.')]   # ditto lines repeat, they do not open entries
            if len(fr) >= 2 and sum(1 for r_ in fr if _isnumw(txt(r_, c_).split()[0] if txt(r_, c_).split() else '')) >= 0.4 * len(fr): anc = c_; break
        if BOOKCOL0:   # 28 Nov (Gipuzkoa book template): the book's first column IS the order number -- never another column (ditto marks in
            anc = 0 if any(filled(r_, 0) for r_ in range(nr)) else None   # 'Lugar' / 'Día' read as 11, 7, 71 made those the anchor)
        info['entry_anchor'] = anc
    ink_starts = None
    if P['ENTRY_NUMBERS'] and nc >= 2 and any(abs(xs[1] - r_) <= 4 for r_ in rule_x):   # 24 Nov v4: digit ink AND read numbers together (union below)
        # 24 Nov (a remote host ranked fix 1-2): the order number is looked for DIRECTLY in the first ruled column -- its ink blobs (digit-sized:
        # >= ENTRY_BLOB_H x line height tall and >= 0.3 x wide; ditto ticks are smaller), clustered by vertical gaps; never on a header row
        a0, a1 = int(xs[0]) + 3, int(xs[1]) - 3
        if a1 - a0 > 4:
            sub = text_ink[:, max(0, a0):max(0, a1)].astype(np.uint8); n_, lab_, stt, _ = cv2.connectedComponentsWithStats(sub, connectivity=8)
            blobs = sorted((int(stt[i][1]), int(stt[i][1] + stt[i][3])) for i in range(1, n_) if stt[i][3] >= P['ENTRY_BLOB_H'] * mh and stt[i][2] >= 0.3 * mh and stt[i][3] <= 3 * mh and stt[i][1] > ys[0])
            cl = []
            for b0_, b1_ in blobs:
                if cl and b0_ - cl[-1][1] < 0.6 * mh: cl[-1][1] = max(cl[-1][1], b1_)
                else: cl.append([b0_, b1_])
            HW = re.compile(r'n[uú]mero|orden|lugar|nombre|apellido|objeto|testigo|fecha|d[ií]a|otorgante|protocol', re.I)
            st_ = []; INKCL = []
            for b0_, b1_ in cl:
                r_ = rowof((b0_ + min(b1_, b0_ + mh)) / 2)
                if HW.search(' '.join(txt(r_, c_) for c_ in range(nc))): continue
                if BOOKCOL0 and not re.search(r'\d', txt(r_, 0)) and any(len(t_) >= 2 and not _isnumw(t_) and sum(ch.isalpha() for ch in t_) >= 2 for t_ in txt(r_, 0).split()): continue   # 28 Nov: word ink (an order number in words cut at the page edge) is not a digit
                if r_ not in st_: st_.append(r_); INKCL.append((r_, rowof(b1_ - 0.2 * mh)))
            if len(st_) >= 2: ink_starts = sorted(st_); info['entry_anchor'] = 'ink'
    if ink_starts is not None and anc is None:
        starts = ([0] if ink_starts[0] != 0 else []) + ink_starts
        groups = [list(range(a, b)) for a, b in zip(starts, starts[1:] + [nr])]; info['group_mode'] = 'entry numbers'; info['entries'] = len(ink_starts)
    elif anc is not None:
        # 24 Nov (Vicent, Gipuzkoa index forms): ONE ROW PER INDEX ENTRY. An entry starts where the order-number column (first column) starts a
        # new number -- digits, or a number in words that does not continue the previous line's number ('Doscientos / ochenta y / ocho' is one
        # number); rows whose first column is empty or continues the number join the entry above; every column is one cell per entry.
        def _ws(r_): return [re.sub(r'[^\wáéíóúñ]', '', (w.get('text') or '').lower()) for w in sorted(G.get((r_, anc), []), key=lambda w: w['_c'][0]) if w['_entry']]
        starts = []; prev = None; dval = {}
        for r_ in range(nr):
            ws = [w for w in _ws(r_) if w]
            if not ws: continue
            if BOOKCOL0 and not (ws[0][:1].isdigit() or ws[0] in NUMW or ws[0].startswith(NUMW_PREF)):   # 28 Nov: the facing page's words may come first
                d_ = [i_ for i_, t_ in enumerate(ws) if re.match(r'^\d{1,4}$', t_)]
                if d_: ws = ws[d_[0]:]
            first = ws[0]; isdig = first[:1].isdigit(); isnum = isdig or first in NUMW or first.startswith(NUMW_PREF)
            cont = prev is not None and (prev[-1] in ('y', 'e') or prev[-1] in HUNDREDS or (prev_raw.rstrip().endswith(('-', '¬', '=')))) and not (first in HUNDREDS or isdig)
            if first in ('y', 'e'): cont = prev is not None
            if (isnum and not cont) or not starts: starts.append(r_)
            prev = ws; prev_raw = txt(r_, anc)
            if BOOKCOL0 and starts and starts[-1] == r_ and isdig: dval[r_] = [int(t_) for t_ in ws if re.match(r'^\d{1,4}$', t_)] or [int(re.sub(r'\D', '', first)[:4] or 0)]
        if BOOKCOL0 and len(dval) >= 3:   # 28 Nov (Gipuzkoa book template): order numbers rise by one per entry -- a digit start off the longest rising
            # chain (steps 1..10, top to bottom; any number read in the row may be its order number) is a stray number (the facing page's text, a
            # misread ditto) and opens no entry
            nodes = [(r_, v_) for r_ in sorted(dval) for v_ in dval[r_]]; best_ = {n_: [n_] for n_ in nodes}
            for i_, (r_, v_) in enumerate(nodes):
                for (r0_, v0_) in nodes[:i_]:
                    if r0_ < r_ and 1 <= v_ - v0_ <= 10 and len(best_[(r0_, v0_)]) + 1 > len(best_[(r_, v_)]): best_[(r_, v_)] = best_[(r0_, v0_)] + [(r_, v_)]
            ch_ = {r_ for r_, _ in max(best_.values(), key=len)}
            if len(ch_) >= 3:
                drop_ = [r_ for r_ in dval if r_ not in ch_]; starts = [r_ for r_ in starts if r_ not in drop_]; info['stray_numbers'] = len(drop_)
        read_starts = set(starts)
        if ink_starts:   # v4: a new entry wherever EITHER the read numbers or the first column's digit ink say so (one missed number no longer merges two);
            # a read start inside an ink cluster's rows and that cluster are the same number
            u = set(starts)
            for a_, b_ in INKCL:
                if not any(a_ - 1 <= r_ <= b_ for r_ in starts): u.add(a_)
            starts = sorted(u); info['entry_anchor'] = f'{anc}+ink'
        if not starts or starts[0] != 0: starts = [0] + starts
        groups = [list(range(a, b)) for a, b in zip(starts, starts[1:] + [nr])]; info['group_mode'] = 'entry numbers'; info['entries'] = len(groups)
    elif key and nr >= 3 and len(keyrows) <= P['KEY_SPARSE'] * nr:
        # sparse keys (a product beside a brace of values, often vertically CENTRED in its group): groups = blocks of rows separated by a
        # vertical gap > GROUP_GAP_FRAC x the median row pitch; a block with several key entries is shared out to its nearest key row
        rc_ = [(ys[r_] + ys[r_ + 1]) / 2 for r_ in range(nr)]; gp = [b - a for a, b in zip(rc_, rc_[1:])]; mg = float(np.median(gp)) if gp else mh
        blocks = [[0]]
        for r_ in range(1, nr):
            if rc_[r_] - rc_[r_ - 1] > P['GROUP_GAP_FRAC'] * mg: blocks.append([r_])
            else: blocks[-1].append(r_)
        groups = []
        for bl in blocks:
            ks = [r_ for r_ in bl if r_ in keyrows]
            if len(ks) <= 1: groups.append(bl); continue
            near = {r_: min(ks, key=lambda k_: (abs(rc_[k_] - rc_[r_]), k_)) for r_ in bl}
            for k_ in ks: groups.append([r_ for r_ in bl if near[r_] == k_])
        info['group_mode'] = 'gap blocks'
    else:
        starts = [r_ for r_ in range(nr) if r_ == 0 or (key and any(filled(r_, k_) for k_ in key))]
        # 23 Nov (Vicent): a text entry over several lines whose numbers stand on its LAST line is one row -- a line without numbers that
        # continues (ends with a hyphen, the next line starts lower-case or is indented further) merges DOWN into the numbers line's row
        numcols = [c_ for c_ in range(nc) if c_ not in (key or [0])[:1] and numc[c_] >= P['KEY_NUM_FRAC'] and fill[c_] >= P['NUMCOL_FILL']]
        if numcols and key:
            k0 = key[0]
            def hasnum(r_): return any(filled(r_, c_) for c_ in numcols)
            def firstw(r_): ws_ = sorted([w for w in G.get((r_, k0), []) if w['_entry']], key=lambda w: w['_c'][0]); return ws_[0] if ws_ else None
            for r_ in range(1, nr):
                if r_ not in starts or hasnum(r_ - 1) or not filled(r_ - 1, k0) or not filled(r_, k0): continue
                t_ = txt(r_ - 1, k0).rstrip(); a_, b_ = firstw(r_ - 1), firstw(r_)
                if t_.endswith(':') or a_ is None or b_ is None: continue
                low = (b_.get('text') or '')[:1].islower(); ind = b_['_c'][0] - a_['_c'][0] >= P['CONT_INDENT_FRAC'] * mh
                if t_.endswith(('-', '¬', '=')) or low or ind:
                    starts.remove(r_); info['num_anchor_merged'] = info.get('num_anchor_merged', 0) + 1
        if not key: starts = list(range(nr))
        groups = [list(range(a, b)) for a, b in zip(starts, starts[1:] + [nr])]; info['group_mode'] = 'key starts'
    if BOOKCOL0 and P['ENTRY_NUMBERS'] and nc >= 4:
        # 28 Nov (Gipuzkoa book template): the order-number column holds no number at all (a continuation page of ditto marks, or numbers written
        # in words / cut off at the image edge): an entry starts on a row whose columns OPEN at once -- >= 3 of the other columns begin with a
        # capital word or a day number ('Ídem | 3. | Don León | Los mismos', 'id | 20 | Sebastián'), 'Lugar' with a place / 'id.' or 'Día' with a
        # marked day among them; continuation rows begin lower-case
        # or with ditto marks. No such row: the page is one entry (the previous page's, continued).
        def _f(r_, c_):
            ws_ = sorted([w for w in G.get((r_, c_), []) if w['_entry']], key=lambda w: w['_c'][0]); return (ws_[0].get('text') or '').strip() if ws_ else ''
        cap = lambda t_: len(t_) >= 2 and t_[0].isupper() and not DITTO.match(t_) and sum(ch.isalpha() for ch in t_) >= 1
        day = lambda t_: bool(re.match(r'^\d{1,2}\s?[º°ºª.oa]$', t_))   # a day with its mark (1º, 3.): ditto marks read as 11 / 7 have none
        day0 = lambda t_: bool(re.match(r'^\d{1,2}\s?[º°ºª.oa]?$', t_)) and 1 <= int(re.match(r'\d+', t_).group()) <= 31
        idw = lambda t_: cap(t_) or bool(re.match(r'^[IiÍí]d(em)?\.?$', t_))   # 'Lugar' opens an entry with a place or 'id.' / 'idem'
        num0 = [r_ for r_ in range(nr) if (lambda t_: bool(t_) and (t_[:1].isdigit() or _isnumw(t_)))(_f(r_, 0))]
        if not num0 and not ink_starts:
            sec = [r_ for r_ in range(nr) if sum(1 for c_ in range(1, nc) if (idw if c_ == 1 else cap)(_f(r_, c_)) or day0(_f(r_, c_))) >= 3 and (idw(_f(r_, 1)) or day(_f(r_, 1)) or day(_f(r_, 2)))]
            starts = sorted(set([0] + sec)); groups = [list(range(a, b)) for a, b in zip(starts, starts[1:] + [nr])]
            info.update(group_mode='entry numbers', entry_anchor='columns', entries=len(sec))
    cells = []; hoff = 0; ncm = 0
    # header
    if hdr_y and head:
        hw = [w for w in head if w['_content']]
        ph = []
        for w in sorted(hw, key=lambda w: (round(((w['_b'][1] + w['_b'][3]) / 2) / mh), w['_c'][0])):
            gap_ = w['_c'][0] - ph[-1][-1]['_c'][2] if ph else 1e9
            # 23 Nov: a letter-spaced group label (H A Y  E N  1 0 0  P A R T E S) stays one phrase while no printed rule cuts the gap
            free_ = ph and gap_ < P['HDR_GAP_LH'] * mh and float(vr[max(0, int(w['_b'][1])):max(int(w['_b'][1]) + 1, int(w['_b'][3])), max(0, int(ph[-1][-1]['_c'][2])):max(int(ph[-1][-1]['_c'][2]) + 1, int(w['_c'][0]))].max(axis=0).max() if gap_ > 0 else 0) == 0
            if ph and abs(((w['_b'][1] + w['_b'][3]) / 2) - ((ph[-1][-1]['_b'][1] + ph[-1][-1]['_b'][3]) / 2)) < 0.5 * mh and (gap_ < P['WORD_GAP_FRAC'] * mh or free_): ph[-1].append(w)
            else: ph.append([w])
        labels = []; used = set()
        # partial-width horizontal rules inside the header band: a phrase just above one labels the columns the rule covers (AÑOS, PAN, CARNE)
        segs = []
        if hdr_y > 4:
            n_, lab_, st_, _ = cv2.connectedComponentsWithStats(hr[:max(1, int(hdr_y) - 3)], connectivity=8)
            for i_ in range(1, n_):
                x_, y_, w_, h_ = st_[i_][:4]
                if w_ < 0.9 * W: segs.append((float(x_), float(x_ + w_), float(y_)))
        for p_ in ph:
            x0, x1 = min(w['_c'][0] for w in p_), max(w['_c'][2] for w in p_); yb = max(w['_b'][3] for w in p_)
            cs = [c_ for c_ in range(nc) if min(x1, xs[c_ + 1]) - max(x0, xs[c_]) > P['SPAN_MIN_FRAC'] * mh]
            for sx0, sx1, sy in segs:
                if 0 <= sy - yb <= 2 * mh and abs((x0 + x1) / 2 - (sx0 + sx1) / 2) <= 0.25 * (sx1 - sx0):   # the label is centred over its rule
                    cs2 = [c_ for c_ in range(nc) if min(sx1, xs[c_ + 1]) - max(sx0, xs[c_]) >= 0.5 * (xs[c_ + 1] - xs[c_])]
                    if len(cs2) > len(cs): cs = cs2
            yt_ = min(w['_b'][1] for w in p_)   # a printed rule through the phrase's own height (not only below it, under a group label)
            ruled = [c_ for c_ in cs[1:] if float(cv2.dilate(vr, np.ones((1, 7), np.uint8))[max(0, int(yt_)):max(int(yt_) + 1, int(yb)), max(0, min(W - 1, int(xs[c_])))].mean()) >= 0.5]
            if ruled: continue   # 23 Nov (Vicent): a printed vertical rule through the header band separates the column heads -- one head per column
            if len(cs) >= 2: labels.append((min(cs), max(cs), p_)); used.update(id(w) for w in p_)
        top = min(0.0, min(w['_b'][1] for w in head) - 1)
        while True:   # labels sharing a column (a label over a label: HAY EN 100 PARTES / DE MATERIA SECA) are one group label
            mg_ = next(((i_, j_) for i_ in range(len(labels)) for j_ in range(i_ + 1, len(labels)) if not (labels[i_][1] < labels[j_][0] or labels[j_][1] < labels[i_][0])), None)
            if mg_ is None: break
            a1, b1, p1 = labels[mg_[0]]; a2, b2, p2 = labels[mg_[1]]; labels = [l_ for k_, l_ in enumerate(labels) if k_ not in mg_] + [(min(a1, a2), max(b1, b2), list(p1) + list(p2))]
        if labels:
            lab_y = max(max(w['_b'][3] for w in p_) for _, _, p_ in labels)
            for a, b, p_ in labels: cells.append(dict(row_nums=[0], column_nums=list(range(a, b + 1)), rect=[xs[a], top, xs[b + 1], lab_y], words=list(p_)))
            under = set(c_ for a, b, _ in labels for c_ in range(a, b + 1))
            for c_ in range(nc):
                ws = [w for w in head if id(w) not in used and colof((w['_c'][0] + w['_c'][2]) / 2) == c_]
                if c_ in under: cells.append(dict(row_nums=[1], column_nums=[c_], rect=[xs[c_], lab_y, xs[c_ + 1], hdr_y], words=ws))
                else: cells.append(dict(row_nums=[0, 1], column_nums=[c_], rect=[xs[c_], top, xs[c_ + 1], hdr_y], words=ws))
            hoff = 2
        else:
            for c_ in range(nc):
                ws = [w for w in head if colof((w['_c'][0] + w['_c'][2]) / 2) == c_]
                cells.append(dict(row_nums=[0], column_nums=[c_], rect=[xs[c_], top, xs[c_ + 1], hdr_y], words=ws))
            hoff = 1
        info['header_labels'] = len(labels)
    # body cells
    empty_rows = set(empty_bands)   # the band between the two lines of a long empty stretch
    FREE = set()
    if P['ENTRY_NUMBERS']:
        # 24 Nov (a remote host ranked fix 4): closing notes / certificates written ACROSS the columns are free text, not cells: a row holding one text
        # line whose words sit in >= FREE_SEPS + 1 columns becomes a full-width row of its own (one cell over all columns), out of the entries
        gst0 = ((read_starts if read_starts is not None and info.get('entry_anchor') != 'columns' else {g[0] for g in groups if g})
                if BOOKCOL0 and info.get('group_mode') == 'entry numbers' else None)   # rows that open an entry by a READ number (digit ink alone may be a flourish)
        for r_ in range(nr):
            byl = {}
            for c_ in range(nc):
                for w in G.get((r_, c_), []):
                    if w['_content']: byl.setdefault(w['line_i'], set()).add(c_)
            if gst0 is not None:   # 28 Nov (Gipuzkoa book template): free text is a line written across >= FREE_SEPS + 1 columns, or the closing
                # formula, never a row that opens a numbered entry (rows of ditto marks fill every column but continue their entry)
                if r_ not in gst0 and (any(len(v) >= P['FREE_SEPS'] + 1 for v in byl.values()) or CLOSING.search(' '.join(txt(r_, c_) for c_ in range(nc)))): FREE.add(r_)
                continue
            if any(len(v) >= P['FREE_SEPS'] + 1 for v in byl.values()): FREE.add(r_); continue
            # PERO cuts a closing note at every printed rule, so it shows as a row filled in >= 4 columns that is NOT an entry start and whose
            # first column holds words (not a number, not a ditto); or the notarial closing formula itself
            rowtxt = ' '.join(txt(r_, c_) for c_ in range(nc)).lower(); gstarts = {g[0] for g in groups if g}
            f0 = txt(r_, 0).split()
            if (sum(1 for c_ in range(nc) if filled(r_, c_)) >= 4 and r_ not in gstarts and f0 and not _isnumw(f0[0]) and f0[0].lower().strip('.,') not in ('y', 'e') and not DITTO.match(f0[0])) or CLOSING.search(rowtxt): FREE.add(r_)
        if os.environ.get('TM_DEBUG_ROWS'): info['row_dump'] = [(r_, sum(1 for c_ in range(nc) if filled(r_, c_)), ' | '.join(txt(r_, c_)[:18] for c_ in range(nc))) for r_ in range(nr)]
        grow = True
        if gst0 is not None:   # 28 Nov (book template): a note runs on over the rows next to its full-width lines -- rows that open no entry and hold
            # words (no ditto marks) in >= 3 columns (>= 2 below the note), or a line over >= 2 columns, join it
            def _wordy(r2, down):
                cs_ = [c_ for c_ in range(nc) if any(w['_content'] for w in G.get((r2, c_), []))]
                dit_ = any(DITTO.match((w.get('text') or '').strip()) for c_ in range(nc) for w in G.get((r2, c_), []))
                byl2 = {}
                for c_ in range(nc):
                    for w in G.get((r2, c_), []):
                        if w['_content']: byl2.setdefault(w['line_i'], set()).add(c_)
                return (len(cs_) >= (2 if down else 3) and not dit_) or any(len(v) >= 2 for v in byl2.values())   # the note runs on downwards
            while FREE and grow:
                grow = False
                for r_ in sorted(FREE):
                    for r2 in (r_ - 1, r_ + 1):
                        if 0 <= r2 < nr and r2 not in FREE and r2 not in gst0 and _wordy(r2, r2 > r_): FREE.add(r2); grow = True
            grow = False
        while FREE and grow:   # a note runs over several lines: neighbours of a free row that fill >= 3 columns and open no numbered entry join it
            grow = False
            for r_ in sorted(FREE):
                for r2 in (r_ - 1, r_ + 1):
                    nf2 = sum(1 for c_ in range(nc) if filled(r2, c_)) if 0 <= r2 < nr else 0
                    if 0 <= r2 < nr and r2 not in FREE and (nf2 >= 3 or (r2 > r_ and nf2 >= 2)):   # the note's last line may be short
                        f2 = txt(r2, 0).split()
                        if f2 and _isnumw(f2[0]) and not f2[0].lower().startswith('mil') and not (nf2 >= 5 and len(f2) > 1 and f2[1][:1].islower()): continue   # '9 no habiendo': a misread 'Y', not an order number
                        FREE.add(r2); grow = True
        if FREE:
            ng = []
            for gr in groups:
                cur = []
                for r_ in gr:
                    if r_ in FREE:
                        if cur: ng.append(cur); cur = []
                        if ng and ng[-1] and all(x in FREE for x in ng[-1]) and ng[-1][-1] == r_ - 1: ng[-1].append(r_)   # one note over several lines: one cell
                        else: ng.append([r_])
                    else: cur.append(r_)
                if cur: ng.append(cur)
            groups = ng; info['free_rows'] = len(FREE); info['free_text'] = [' '.join(txt(r_, c_) for c_ in range(nc))[:80] for r_ in sorted(FREE)]
    if globals().get('BOOK') and P['ENTRY_NUMBERS'] and groups and os.environ.get('BOOK_ROW_RULES', '1') == '1':
        # 30 Nov (Vicent, cell-IoU test): in the pre-printed books the clerk rules off each entry with a pen line across the table. An entry
        # boundary takes that drawn rule when one lies between the two entries' text (crossing >= BOOK_HRULE of the table width); a drawn rule
        # between two lines of ONE entry, with text below it, also opens a new entry (the text missed it). The table's last entry reaches the
        # frame's foot (the block was extended to it), unless a drawn rule below the last text closes the table there.
        hr2 = cv2.morphologyEx(ink, cv2.MORPH_OPEN, np.ones((1, max(15, int(W / 30))), np.uint8))
        hp_ = (hr2[:, int(max(0, xs[0])):int(max(xs[0] + 1, min(W, xs[nc])))] > 0).mean(axis=1)   # ink is 0/1
        drawn = [(a + b) / 2 for a, b in _runs(hp_ >= BOOK_HRULE) if (a + b) / 2 > ys[0] + 0.5 * mh]
        rc_ = [(ys[r_] + ys[r_ + 1]) / 2 for r_ in range(nr)]; info['drawn'] = [int(d_) for d_ in drawn]; info['hp_top'] = sorted([(round(float(hp_[i_]), 2), i_) for i_ in range(len(hp_))], reverse=True)[:12:3]; info['ys_b'] = [int(v_) for v_ in ys]; info['H_'] = H
        if BOOK_SPLIT:
            ng_ = []
            for gr in groups:
                cur_ = [gr[0]]
                for r_ in gr[1:]:
                    if any(rc_[r_ - 1] < d_ < rc_[r_] for d_ in drawn) and sum(1 for c_ in range(nc) if filled(r_, c_)) >= 1: ng_.append(cur_); cur_ = [r_]; info['rule_splits'] = info.get('rule_splits', 0) + 1
                    else: cur_.append(r_)
                ng_.append(cur_)
            groups = ng_
        for gi_ in range(1, len(groups)):
            s_, p_ = groups[gi_][0], groups[gi_ - 1][-1]
            if p_ + 1 != s_: continue
            near = [d_ for d_ in drawn if rc_[p_] < d_ < rc_[s_]]
            if near: ys[s_] = min(near, key=lambda d_: abs(d_ - ys[s_])); info['rows_on_rules'] = info.get('rows_on_rules', 0) + 1
        last_ = groups[-1][-1]; below = [d_ for d_ in drawn if d_ > rc_[last_]]
        ys[last_ + 1] = min(below) if below and min(below) < H - mh else float(H - 1)
    for gr in groups:
        gr = [r_ for r_ in gr if r_ not in empty_rows]
        if not gr: continue
        if all(r_ in FREE for r_ in gr):
            r0_, r1_ = gr[0], gr[-1]; cells.append(dict(rng=(r0_, r1_ + 1, 0, nc - 1), row_nums=[r_ + hoff for r_ in gr], column_nums=list(range(nc)), rect=[xs[0], ys[r0_], xs[nc], ys[r1_ + 1]], words=[w for r_ in gr for c_ in range(nc) for w in G.get((r_, c_), [])], free=True))
            continue
        done = set()
        for r_ in gr:   # body spans (phrases crossing separators) take their columns in that row
            for a, b in ([] if info.get('group_mode') == 'entry numbers' else bspan.get(r_, [])):   # entry rows: overflowing handwriting does not split the entry
                if any((r_, c_) in done for c_ in range(a, b + 1)): continue
                cells.append(dict(rng=(r_, r_ + 1, a, b), row_nums=[r_ + hoff], column_nums=list(range(a, b + 1)), rect=[xs[a], ys[r_], xs[b + 1], ys[r_ + 1]], words=[w for c_ in range(a, b + 1) for w in G.get((r_, c_), [])]))
                done.update((r_, c_) for c_ in range(a, b + 1))
        for c_ in range(nc):
            rr = [r_ for r_ in gr if (r_, c_) not in done]
            if not rr: continue
            ent = [r_ for r_ in rr if filled(r_, c_)]
            if c_ in key or len(ent) <= 1 or info.get('group_mode') == 'entry numbers' or (info.get('group_mode') == 'gap blocks' and len(gr) >= 3 and len(ent) < len(gr) / 2):   # unit cells beside a brace span it
                runs_ = [rr]
            else:
                runs_ = []
                for r_ in rr:
                    if not runs_: runs_.append([r_]); continue
                    if not filled(r_, c_): runs_[-1].append(r_); continue
                    above = [x for x in runs_[-1] if filled(x, c_)]
                    t_ = txt(above[-1], c_).rstrip() if above else ''
                    ends = bool(re.search(r'[.:;]$', t_)) or bool(re.search(r'\d$', t_))
                    indent = min(w['_c'][0] for w in G[(r_, c_)] if w['_entry']) - left_edge[c_] >= P['CONT_INDENT_FRAC'] * mh
                    cur_t = txt(r_, c_).strip(); numeric = bool(NUM.match(cur_t)) or bool(NUM.match(t_))
                    if above and not numeric and (t_.endswith(('-', '¬', '=')) or not ends or indent): runs_[-1].append(r_); ncm += 1   # numbers never continue (right-aligned != indented)
                    else: runs_.append([r_])
            for run in runs_:
                # contiguous rows only (a span never jumps over a body-span row)
                seg = [[run[0]]]
                for r_ in run[1:]:
                    if r_ == seg[-1][-1] + 1: seg[-1].append(r_)
                    else: seg.append([r_])
                for sg in seg:
                    cells.append(dict(rng=(sg[0], sg[-1] + 1, c_, c_), row_nums=[r_ + hoff for r_ in sg], column_nums=[c_], rect=[xs[c_], ys[sg[0]], xs[c_ + 1], ys[sg[-1] + 1]], words=[w for r_ in sg for w in G.get((r_, c_), [])]))
    # geometry back to the crop frame + metrics
    # per-column row boundaries: a row separator is the minimum-ink path between two row clusters ACROSS the columns: inside each column
    # band it may shift up to COL_ROW_DEV x the row pitch from the global line to that column's own whitest pixel row (label lines and
    # numbers sit at slightly different heights); it stays straight within a column
    # each column band in two halves: a row boundary may tilt inside a column (a wide label column whose print is not parallel to the
    # number columns) -- the left and right halves each take their own whitest pixel row, joined by a straight segment
    colink = {}
    for c_ in range(nc):
        a0, a1 = max(0, int(xs[c_])), min(W, max(int(xs[c_]) + 2, int(xs[c_ + 1]))); m_ = (a0 + a1) // 2
        colink[(c_, 0)] = text_ink[:, a0:m_].sum(axis=1).astype(np.float64); colink[(c_, 1)] = text_ink[:, m_:a1].sum(axis=1).astype(np.float64)
    pitch_ = info.get('row_pitch') or mh; dev = max(1, int(P['COL_ROW_DEV'] * pitch_)); YC = {}
    def ycol(r_, c_, half=0):
        if r_ <= 0 or r_ >= nr: return ys[r_]
        k_ = (r_, c_, half)
        if k_ not in YC:
            g0 = int(ys[r_]); lo_ = max(int(ys[r_ - 1]) + 1, g0 - dev); hi_ = min(int(ys[r_ + 1]) - 1, g0 + dev)
            if hi_ <= lo_: YC[k_] = ys[r_]
            else:
                seg = colink[(c_, half)][lo_:hi_ + 1]; mn = seg.min(); ii = np.where(seg <= mn)[0]; YC[k_] = float(lo_ + ii[np.argmin(np.abs(lo_ + ii - ys[r_]))])
        return YC[k_]
    def yseg(r_, c_):   # (y at the column's left edge, y at its right edge): the two half-band picks extended to the edges
        yl, yr = ycol(r_, c_, 0), ycol(r_, c_, 1)
        if yl == yr: return yl, yr
        return yl - (yr - yl) / 2, yr + (yr - yl) / 2
    def back_pts(pts):
        a_ = np.array([[x, y, 1] for x, y in pts], dtype=np.float64) @ Mi.T
        return [[round(float(x), 1), round(float(y), 1)] for x, y in a_]
    def back(rect): return back_pts([(rect[0], rect[1]), (rect[2], rect[1]), (rect[2], rect[3]), (rect[0], rect[3])])
    SEAM = {}; TOUCH = [0]; ROWW = {}
    for (r_, c_), ws_ in G.items():
        ROWW.setdefault(r_, []).extend(w for w in ws_ if (w.get('text') or '').strip() and not PIPE.match((w.get('text') or '').strip()))
    # seams see FAINT print too: a second, more sensitive binarisation (SEAM_BIN_C) of the deskewed crop, rules removed
    g2 = cv2.warpAffine(np.asarray(crop.convert('L')), M, (W, H), flags=cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE)
    seam_ink = (cv2.adaptiveThreshold(g2, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, blk, P['SEAM_BIN_C']) > 0).astype(np.uint8)
    seam_ink = seam_ink * (1 - cv2.dilate(rules, np.ones((3, 3), np.uint8)))
    def seam(r_, c_):
        """row boundary r_ inside column c_: the minimum-ink path (dynamic programming over SEAM_STEP-pixel x bins, one pixel up or down per
        bin, a small cost per step) through the window of +-COL_ROW_DEV x pitch around the global line -- it follows the gap between the two
        rows even when the label print is not parallel to the number columns. Returns [(x, y)] from the column's left to its right edge."""
        if (r_ <= 0 and not (r_ == 0 and hdr_y > 0)) or r_ >= nr: return [(xs[c_], ys[r_]), (xs[c_ + 1], ys[r_])]   # row 0 under a header: a seam too (header text above, row-0 text below)
        k_ = (r_, c_)
        if k_ in SEAM: return SEAM[k_]
        g0 = int(ys[r_]); lo_ = max(int(ys[r_ - 1]) + 1, g0 - dev); hi_ = min(int(ys[r_ + 1]) - 1, g0 + dev)
        x0_, x1_ = max(0, int(xs[c_])), min(W, max(int(xs[c_]) + 1, int(xs[c_ + 1]))); st_ = max(1, int(P['SEAM_STEP']))
        # HARD RULE (Vicent, 23 Nov): a cell contains its text -- the boundary is at or below the bottom of the upper row's words (descenders
        # included) and at or above the top of the lower row's words; the seam searches only that gap. Rows that touch: the bottom of the upper row.
        ov = lambda w: min(w['_b'][2], xs[c_ + 1]) - max(w['_b'][0], xs[c_]) >= 0.3 * max(1.0, w['_b'][2] - w['_b'][0])   # every word reaching into this column (span phrases too)
        up_ = [w for w in (ROWW.get(r_ - 1, []) if r_ > 0 else [h_ for h_ in head if (h_.get('text') or '').strip()]) if ov(w)]; dn_ = [w for w in ROWW.get(r_, []) if ov(w)]
        if x1_ - x0_ < 2 * st_:
            ub = max([w['_b'][3] for w in up_] or [-1e9]); lt = min([w['_b'][1] for w in dn_] or [1e9])
            yy = float(ub) if ub > -1e9 and (lt <= ub or lt >= 1e9) else (float(lt) if lt < 1e9 and ub <= -1e9 else ((ub + lt) / 2 if ub > -1e9 else ys[r_]))
            SEAM[k_] = [(xs[c_], yy), (xs[c_ + 1], yy)]; return SEAM[k_]
        nb = (x1_ - x0_) // st_; bx0 = x0_ + np.arange(nb) * st_; bx1 = bx0 + st_
        # HARD RULE per stretch: in every x-bin the boundary lies at or below the bottom of the upper row's words above that bin and at or
        # above the top of the lower row's words below it (a tilted row gets a tilted boundary); where they interlock: the upper row's bottom
        LO = np.full(nb, -1e9); HI = np.full(nb, 1e9)
        for w in up_:
            m_ = (bx1 > w['_b'][0]) & (bx0 < w['_b'][2]); LO[m_] = np.maximum(LO[m_], w['_b'][3])
        for w in dn_:
            m_ = (bx1 > w['_b'][0]) & (bx0 < w['_b'][2]); HI[m_] = np.minimum(HI[m_], w['_b'][1])
        wlo = int(max((int(ys[r_ - 1]) + 1) if r_ > 0 else 0, min(g0 - dev, int(np.min(np.where(LO > -1e9, LO, g0))), int(np.min(np.where(HI < 1e9, HI, g0))))))
        whi = int(min(int(ys[r_ + 1]) - 1, max(g0 + dev, int(np.ceil(np.max(np.where(LO > -1e9, LO, g0)))) + 1, int(np.max(np.where(HI < 1e9, HI, g0))))))
        if whi <= wlo: SEAM[k_] = [(xs[c_], ys[r_]), (xs[c_ + 1], ys[r_])]; return SEAM[k_]
        band = seam_ink[wlo:whi + 1, x0_:x1_].astype(np.float64)
        C = band[:, :nb * st_].reshape(band.shape[0], nb, st_).sum(axis=2)
        yr = np.arange(wlo, whi + 1)[:, None]
        C += P['SEAM_DEV'] * np.abs(yr - ys[r_]) / max(1.0, dev)   # mild pull to the global line
        tch = LO > HI
        if tch.any(): TOUCH[0] += 1
        lo2 = np.where(tch, LO, LO); hi2 = np.where(tch, LO + 1, HI)   # interlocking: the upper row's bottom
        C += 1e6 * ((yr < np.ceil(lo2)[None, :]) | (yr > np.floor(hi2)[None, :] + (tch[None, :] * 0)))
        K_ = int(P['SEAM_MAXSTEP']); D = C.copy(); B = np.zeros(C.shape, np.int8); nr_ = C.shape[0]
        for j in range(1, nb):   # the path may move up to SEAM_MAXSTEP px per bin (a cost per pixel moved)
            prev = D[:, j - 1]; best = prev.copy(); arg = np.zeros(nr_, np.int8)
            for k in range(1, K_ + 1):
                upk = np.r_[np.full(k, np.inf), prev[:-k]] + k * P['SEAM_STEP_COST']; dnk = np.r_[prev[k:], np.full(k, np.inf)] + k * P['SEAM_STEP_COST']
                m1 = upk < best; best = np.where(m1, upk, best); arg = np.where(m1, k, arg)
                m2 = dnk < best; best = np.where(m2, dnk, best); arg = np.where(m2, -k, arg)
            D[:, j] += best; B[:, j] = arg
        y_ = int(D[:, -1].argmin()); path = [0] * nb
        for j in range(nb - 1, -1, -1):
            path[j] = y_
            if j: y_ = y_ - int(B[y_, j])
        pts = [(float(x0_ + j * st_ + st_ / 2), float(wlo + path[j])) for j in range(nb)]
        SEAM[k_] = [(xs[c_], pts[0][1])] + pts + [(xs[c_ + 1], pts[-1][1])]
        return SEAM[k_]
    # 23 Nov (Vicent): column borders SNAP to the printed vertical rules -- per rule separator, the rule's x along y (vertical-rule pixels
    # within +-SNAP_LH line heights, per band of half a line height; gaps interpolated), so the border follows a slightly bent rule
    RX = {}
    vstep = max(2, int(0.5 * mh)); yy_ = np.arange(0, H, vstep)
    for si, x_ in enumerate(xs[1:-1], start=1):
        if not any(abs(x_ - r_) <= 4 for r_ in rule_x): continue
        a0 = max(0, int(x_ - P['SNAP_LH'] * mh)); a1 = min(W, int(x_ + P['SNAP_LH'] * mh) + 1); pts_ = []
        for y_ in yy_:
            band = vr[y_:y_ + vstep, a0:a1]
            if band.size and band.sum(axis=0).max() >= 0.5 * band.shape[0]:
                cs_ = band.sum(axis=0); m_ = np.where(cs_ >= 0.5 * cs_.max())[0]; pts_.append((y_ + vstep / 2, a0 + float(m_.mean())))
        if len(pts_) >= 3:
            py_ = np.array([p_[0] for p_ in pts_]); px_ = np.array([p_[1] for p_ in pts_])
            px_ = np.array([float(np.median(px_[max(0, i_ - 2):i_ + 3])) for i_ in range(len(px_))])   # a stray tick does not bend the border
            RX[si] = (py_, px_)
    info['rules_snapped'] = len(RX)
    def snap(pts):   # points on a rule separator's x take the rule's x at their y; vertical edges densified (every half line height)
        out_ = []
        for (x0, y0), (x1, y1) in zip(pts, pts[1:] + pts[:1]):
            out_.append((x0, y0))
            if abs(x1 - x0) < 0.5 and abs(y1 - y0) > vstep:
                n_ = int(abs(y1 - y0) / vstep)
                for t_ in range(1, n_): out_.append((x0, y0 + (y1 - y0) * t_ / n_))
        res = []
        for x_, y_ in out_:
            si = next((i_ for i_ in RX if abs(x_ - xs[i_]) < 0.5), None)
            res.append((float(np.interp(y_, RX[si][0], RX[si][1])) if si is not None else x_, y_))
        return res
    def body_poly(rng):
        r0, r1, a, b = rng; top = []; bot = []
        for c_ in range(a, b + 1): top += seam(r0, c_)
        for c_ in range(b, a - 1, -1): bot += seam(r1, c_)[::-1]
        return back_pts(snap(top + bot))
    out = []
    for c in cells:
        if 'rng' in c and not c['words'] and c['rng'][1] - c['rng'][0] >= 2 and info.get('group_mode') != 'entry numbers': continue   # entry rows: every column of every entry is a cell, empty or not   # no row (and no cell) where there is no text: an empty span is not drawn
        if 'rng' in c: poly = body_poly(c['rng'])
        elif hdr_y > 0 and abs(c['rect'][3] - hdr_y) < 0.5:   # a header cell ends on the seam under the header (the shared boundary with row 0)
            cs_ = c['column_nums']; bot_ = []
            for cc_ in sorted(cs_, reverse=True): bot_ += seam(0, cc_)[::-1]
            poly = back_pts(snap([(c['rect'][0], c['rect'][1]), (c['rect'][2], c['rect'][1])] + bot_))
        else: poly = back_pts(snap([(c['rect'][0], c['rect'][1]), (c['rect'][2], c['rect'][1]), (c['rect'][2], c['rect'][3]), (c['rect'][0], c['rect'][3])]))
        xs_ = [p[0] for p in poly]; ys_ = [p[1] for p in poly]
        out.append(dict(row_nums=c['row_nums'], column_nums=c['column_nums'], polygon=poly, bbox=[min(xs_), min(ys_), max(xs_), max(ys_)], cell_text='',
                        words=[w['_orig'] if '_orig' in w else {k: v for k, v in w.items() if not k.startswith('_') and k != 'line_i'} for w in c['words']], _rect=c['rect']))
    cut = 0
    for w in words:
        if not w['_content']: continue
        b0 = w['_c']; sh_ = P['ROW_SHRINK'] * (b0[3] - b0[1]); b = [b0[0], b0[1] + sh_, b0[2], b0[3] - sh_]; a = max(1.0, (b[2] - b[0]) * (b[3] - b[1]))   # glyph core (no ascender/descender margin)
        n = sum(1 for c in cells if (max(0, min(b[2], c['rect'][2]) - max(b[0], c['rect'][0])) * max(0, min(b[3], c['rect'][3]) - max(b[1], c['rect'][1]))) / a > 0.15)
        cut += n > 1
    vrd = cv2.dilate(vr, np.ones((1, 5), np.uint8)); iou = []; inkc = []
    for x in seps:
        xi = int(round(x)); col = vrd[by0:by1 + 1, max(0, xi)]; iou.append(float(col.mean()) if col.size else 0.0)
        inkc.append(float(text_ink[by0:by1 + 1, max(0, min(W - 1, xi))].mean()) if by1 > by0 else 0.0)
    for y in ysep:
        yi = int(round(y)); inkc.append(float(text_ink[min(H - 1, yi), :].mean()))
    info.update(rows_touching=TOUCH[0], rows=nr + hoff, body_rows=nr, header_rows=hoff, words=sum(1 for w in words if w['_content']), words_cut=cut, cont_merged=ncm,
                rule_iou=round(float(np.mean(iou)), 3) if iou else None, ink_cut=round(float(np.mean(inkc)), 4) if inkc else 0.0,
                groups=sum(1 for g_ in groups if len(g_) >= 2), body_spans=sum(len(v) for v in bspan.values()), words_crossing_separator=0, header_spans=info.get('header_labels', 0))
    filled_rows = {}
    for c in out:
        if c['words'] and len(c['row_nums']) == 1: filled_rows[c['row_nums'][0]] = filled_rows.get(c['row_nums'][0], 0) + 1
    info['orphan_body_rows'] = sum(1 for r_ in range(hoff, nr + hoff) if filled_rows.get(r_, 0) == 1)
    return out, info


BOOK_HRULE = float(os.environ.get('BOOK_HRULE', '0.5')); BOOK_SPLIT = os.environ.get('BOOK_SPLIT', '1') == '1'   # 30 Nov: drawn entry rules (book pages only)


def build(crop, lines, W, H, qwen_k=None):
    """Panels first (8. facing half-tables in one block): a strong full-height vertical rule in the middle PANEL_MID of the frame whose two
    sides repeat the same header words (>= PANEL_HEAD_REP of the smaller set, top PANEL_HEAD_FRAC of the frame) and whose text-line rows do not line up (< PANEL_ALIGN of the left rows have a right row within ROW_PITCH_FRAC x pitch) splits the frame;
    each panel is fitted on its own (its own rows), columns numbered left to right across panels."""
    hs = sorted(l['box'][3] - l['box'][1] for l in lines) or [10]; mh = max(6.0, float(hs[len(hs) // 2]))
    g = np.asarray(crop.convert('L')); ink = (cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, max(15, int(P['BIN_BLOCK_FRAC'] * mh) | 1), P['BIN_C']) > 0).astype(np.uint8)
    vr = cv2.dilate(cv2.morphologyEx(ink, cv2.MORPH_OPEN, np.ones((max(int(P['VRULE_MIN_LH'] * mh), int(P['VRULE_FRAC'] * H)), 1), np.uint8)), np.ones((1, 7), np.uint8)); vp = vr.mean(axis=0)
    cands = [(s + e) // 2 for s, e in _runs(vp >= P['PANEL_RULE']) if P['PANEL_MID'][0] * W <= (s + e) / 2 <= P['PANEL_MID'][1] * W]
    tried = []
    a0_ = _slant(ink); ink0 = cv2.warpAffine(ink, cv2.getRotationMatrix2D((W / 2, H / 2), a0_, 1.0), (W, H), flags=cv2.INTER_NEAREST)
    cl_ = max(1, int(P['CLOSE_PX'])); hr0 = cv2.morphologyEx(cv2.morphologyEx(ink0, cv2.MORPH_CLOSE, np.ones((1, cl_), np.uint8)), cv2.MORPH_OPEN, np.ones((1, max(3, int(P['HRULE_FRAC'] * W))), np.uint8))
    vr0 = cv2.morphologyEx(cv2.morphologyEx(ink0, cv2.MORPH_CLOSE, np.ones((cl_, 1), np.uint8)), cv2.MORPH_OPEN, np.ones((max(int(P['VRULE_MIN_LH'] * mh), int(P['VRULE_FRAC'] * H)), 1), np.uint8))
    if _lattice(hr0, vr0, mh, W, H) is not None: cands = []   # a ruled lattice is one grid: never split into panels
    if P['ENTRY_NUMBERS']: cands = []   # 24 Nov v5 (Gipuzkoa index forms): one table = one set of entry rows for ALL columns (spreads are split before)
    flat = curvature(lines, W, mh)[0] < P['CURVE_MIN']   # two slants = facing pages only on a flat page (a curved page has many slants)
    # 23 Nov: facing pages -- two page borders (rules) a little apart with no text between them are the book's GUTTER: try that split first
    allr = [(s_ + e_) / 2 for s_, e_ in _runs(vp >= P['PANEL_RULE'])]; gut = []; GUT = {}
    for xa, xb in zip(allr, allr[1:]):
        if P['DOUBLE_FRAC'] * mh < xb - xa <= P['GUTTER_MAX_LH'] * mh and P['PANEL_MID'][0] * W <= (xa + xb) / 2 <= P['PANEL_MID'][1] * W and \
                sum(1 for l in lines for w in (l.get('words') or []) if is_content(w.get('text') or '') and xa < (w['box'][0] + w['box'][2]) / 2 < xb) <= 2:   # (stray OCR noise in the shadow)
            gut.append(int((xa + xb) / 2)); GUT[int((xa + xb) / 2)] = (int(xa), int(xb))
    cands = [] if P['ENTRY_NUMBERS'] else gut + [c for c in cands if c not in gut]
    if DEBUG.get('drift_print'): print('GUTTER allr', [int(v) for v in allr], 'vp_runs', [(int(s_), int(e_), round(float(vp[s_:e_].max()), 2)) for s_, e_ in _runs(vp >= 0.3)], 'gut', gut, 'mh', mh, 'W', W)
    for x in cands:
        def side(left):   # a PERO line may run across the gutter: split it by WORD centre, each side keeps its own words
            out_ = []
            for l in lines:
                ws = [w for w in (l.get('words') or []) if (((w['box'][0] + w['box'][2]) / 2) < x) == left]
                if not ws: continue
                bb = [min(w['box'][0] for w in ws), min(w['box'][1] for w in ws), max(w['box'][2] for w in ws), max(w['box'][3] for w in ws)]
                out_.append(dict(l, box=bb, words=ws, baseline=[p_ for p_ in (l.get('baseline') or []) if (p_[0] < x) == left]))
            return out_
        L_ = side(True); R_ = side(False)
        if len(L_) < 5 or len(R_) < 5: continue
        cl = sorted((l['box'][1] + l['box'][3]) / 2 for l in L_); cr = sorted((l['box'][1] + l['box'][3]) / 2 for l in R_)
        dif = [b - a for a, b in zip(cl, cl[1:]) if b - a > 0.3 * mh]; pitch = float(np.median(dif)) if dif else mh
        ok = sum(1 for y in cl if min(abs(y - z) for z in cr) <= P['ROW_PITCH_FRAC'] * pitch * 0.5) / len(cl)
        top = lambda LL: {re.sub(r'\W', '', (w.get('text') or '').lower()) for l in LL if l['box'][1] < P['PANEL_HEAD_FRAC'] * H for w in (l.get('words') or []) if is_content(w.get('text') or '')} - {''}
        hl, hr_ = top(L_), top(R_); rep = len(hl & hr_) / max(1, min(len(hl), len(hr_)))   # the two panels repeat the same header words
        tried.append((int(x), round(ok, 2), round(rep, 2)))
        sl_l, sl_r = _slant(ink[:, :int(x)]), _slant(ink[:, int(x):]); tried[-1] = tried[-1] + (round(sl_l - sl_r, 2),)
        # 23 Nov: the two sides must have the SAME STRUCTURE (an index printed in two columns: text + page numbers, twice): lines on both sides
        # mostly start with a word (not a number) and their content x-coverage profiles (normalised to the side width) correlate. A table
        # whose right half is only number columns (revista_catolica 52/47) is one table, whatever its header words repeat.
        def prof(LL, x0_, x1_):
            hst = np.zeros(40); n_ = 0; al = 0
            for l in LL:
                ws_ = sorted([w for w in (l.get('words') or []) if is_content(w.get('text') or '')], key=lambda w: w['box'][0])
                if not ws_: continue
                n_ += 1; al += sum(ch.isalpha() for ch in ws_[0]['text']) > sum(ch.isdigit() for ch in ws_[0]['text'])
                m_ = np.zeros(40, bool)
                for w in ws_:
                    a_ = int(40 * (w['box'][0] - x0_) / max(1, x1_ - x0_)); b_ = int(math.ceil(40 * (w['box'][2] - x0_) / max(1, x1_ - x0_))); m_[max(0, a_):max(0, min(40, b_))] = True
                hst += m_
            return hst / max(1, n_), al / max(1, n_)
        pl, al_l = prof(L_, 0, x); pr, al_r = prof(R_, x, W)
        sim = float(np.corrcoef(pl, pr)[0, 1]) if pl.std() > 0 and pr.std() > 0 else 0.0
        same = al_l >= P['PANEL_ALPHA'] and al_r >= P['PANEL_ALPHA'] and sim >= P['PANEL_SIM']
        tried[-1] = tried[-1] + (round(sim, 2), round(al_l, 2), round(al_r, 2))
        if not (same or (flat and abs(sl_l - sl_r) > P['SLANT_SPLIT']) or (x in gut and ok < P['PANEL_ALIGN'])): continue   # two-column index, or facing pages (two slants)
        out = []; info = dict(method='matrix', panels=2, panel_x=int(x), panel_align=round(ok, 2)); coff = 0
        fits = []
        xl_, xr_ = GUT.get(x, (int(x), int(x)))   # at a gutter each page ends at its own border rule
        for (x0, x1, LL) in ((0, xl_ + 2, L_), (xr_ - 2, W, R_)):
            sub = crop.crop((x0, 0, x1, H)); sl = [dict(l, box=[l['box'][0] - x0, l['box'][1], l['box'][2] - x0, l['box'][3]],
                                                     words=[dict(w, box=[w['box'][0] - x0, w['box'][1], w['box'][2] - x0, w['box'][3]], _orig=w) for w in (l.get('words') or [])]) for l in LL]
            fits.append([x0, x1, sub, sl] + list(_build_dw(sub, sl, x1 - x0, H, None)))
        if same and all(f[4] is not None for f in fits) and fits[0][5]['cols'] != fits[1][5]['cols']:   # 23 Nov: the two halves of a
            k_ = max(f[5]['cols'] for f in fits)   # two-column index have the same columns: the poorer half takes the richer half's count as its prior
            for f in fits:
                if f[5]['cols'] < k_:
                    c2, i2 = _build_dw(f[2], f[3], f[1] - f[0], H, k_)
                    if c2 is not None and i2['cols'] == k_: f[4], f[5] = c2, i2; info['panel_cols_from_twin'] = True
        for x0, x1, sub, sl, cells, inf in fits:
            if cells is None: continue
            for c in cells:
                left_ = x0 == 0   # the two panels share one gutter line; their outer borders stay where the fit put them (holding every word)
                c['column_nums'] = [k + coff for k in c['column_nums']]; c['polygon'] = [[(x1 if left_ and abs(p_[0] + x0 - x1) < 1.5 * mh else (x0 if not left_ and abs(p_[0]) < 1.5 * mh else p_[0] + x0)), p_[1]] for p_ in c['polygon']]
                c['bbox'] = [c['bbox'][0] + x0, c['bbox'][1], c['bbox'][2] + x0, c['bbox'][3]]; c['_rect'] = None
            coff += inf['cols']; out += cells
            for k in ('words_cut', 'cont_merged', 'groups', 'body_spans', 'orphan_body_rows'): info[k] = info.get(k, 0) + (inf.get(k) or 0)
            for k in ('rows', 'header_rows'): info[k] = max(info.get(k, 0), inf.get(k) or 0)
            info.setdefault('panel_info', []).append({k: inf.get(k) for k in ('cols', 'rows', 'header_rows', 'rule_iou', 'ink_cut', 'col_source', 'slant_deg', 'curvature', 'dewarped', 'valleys', 'xcov_lohi', 'merged_empty', 'qwen_k')})
            info['dewarped'] = bool(info.get('dewarped')) or bool(inf.get('dewarped')); info['curvature'] = max(info.get('curvature') or 0, inf.get('curvature') or 0)
            info['rule_iou'] = round(float(np.mean([pi['rule_iou'] for pi in info['panel_info'] if pi['rule_iou'] is not None] or [0])), 3)
            info['ink_cut'] = round(float(np.mean([pi['ink_cut'] for pi in info['panel_info']])), 4)
        info['panel_tried'] = tried
        info.update(cols=coff, col_source='panels', qwen_k=qwen_k, qwen_agrees=None, slant_deg=None, key_cols=None, header_labels=None, words_crossing_separator=0, header_spans=0)
        return out, info
    cells, inf = _build_dw(crop, lines, W, H, qwen_k); inf['panel_tried'] = tried; inf['panel_cands'] = len(cands); inf['vp_mid_max'] = round(float(vp[int(P['PANEL_MID'][0] * W):int(P['PANEL_MID'][1] * W)].max()), 2)
    return cells, inf


def _row_points(lines, mh):
    """baseline points per printed ROW: table lines are short (one cell each), so the lines are first clustered into rows by their centres
    (gap <= 0.45 x the median line pitch, at most ROW_TOL x line height); a row's points = its lines' PERO baseline polylines (>= 3 points)
    or their word bottoms"""
    ls = sorted(lines, key=lambda l: (l['box'][1] + l['box'][3]) / 2)
    cen = [(l['box'][1] + l['box'][3]) / 2 for l in ls]
    dif = [b_ - a_ for a_, b_ in zip(cen, cen[1:]) if b_ - a_ > 0.3 * mh]; pitch = float(np.median(dif)) if dif else mh
    tol = max(0.25 * mh, min(P['ROW_TOL'] * mh, P['ROW_PITCH_FRAC'] * pitch)); groups = []
    for l, c in zip(ls, cen):
        if groups and c - groups[-1][-1][1] <= tol: groups[-1].append((l, c))
        else: groups.append([(l, c)])
    out = []
    for g in groups:
        pts = []
        for l, _ in g:
            bl = l.get('baseline') or []
            pts += [(float(p_[0]), float(p_[1])) for p_ in bl] if len(bl) >= 3 else [((w['box'][0] + w['box'][2]) / 2, float(w['box'][3])) for w in (l.get('words') or []) if is_entry(w.get('text') or '')]
        if len(pts) >= 3: out.append(sorted(pts))
    return out


def _line_points(lines):
    """per text line: (x, y) points along its baseline -- the PERO baseline polyline when it has >= 3 points, else the bottoms of its words"""
    out = []
    for l in lines:
        bl = l.get('baseline') or []
        # a real PERO polyline (>= 3 points) when there is one; else the centres of the line's words (ALTO BASELINE is often one flat y)
        pts = [(float(p_[0]), float(p_[1])) for p_ in bl] if len(bl) >= 3 else [((w['box'][0] + w['box'][2]) / 2, (w['box'][1] + w['box'][3]) / 2) for w in (l.get('words') or []) if is_content(w.get('text') or '')]
        if len(pts) >= P['DW_BL_PTS']: out.append(pts)
    return out


def curvature(lines, W, mh):
    """median sagitta of the baselines (quadratic fit over lines spanning >= 0.4 W), in line heights: 0 for straight (even slanted) lines"""
    sg = []
    for pts in _row_points(lines, mh):
        xs_ = np.array([p_[0] for p_ in pts]); ys_ = np.array([p_[1] for p_ in pts])
        span = xs_.max() - xs_.min()
        if span < 0.4 * W or len(pts) < 4: continue
        a = np.polyfit(xs_, ys_, 2)[0]; sg.append(abs(a) * (span / 2) ** 2)
    return (float(np.median(sg)) / mh, len(sg)) if sg else (0.0, 0)


def _pitch(lines, mh):
    """row pitch from vertically stacked lines: for each line the nearest line below that overlaps it horizontally (>= half the narrower)"""
    dif = []
    for l in lines:
        b = l['box']; cy = (b[1] + b[3]) / 2; best = None
        for m in lines:
            c = m['box']; cy2 = (c[1] + c[3]) / 2
            if cy2 - cy > 0.5 * mh and min(b[2], c[2]) - max(b[0], c[0]) >= 0.5 * min(b[2] - b[0], c[2] - c[0]) and (best is None or cy2 - cy < best): best = cy2 - cy
        if best is not None and best < 4 * mh: dif.append(best)
    return float(np.median(dif)) if len(dif) >= 3 else 1.3 * mh


def drift_field(crop, lines, W, H, mh):
    """23 Nov (Vicent: 'measure the drift across the width'): the vertical drift of the printed rows from left to right, measured on the
    image. The text ink (long rules removed) is cut into vertical strips (DRIFT_STRIP_LH x line height wide) and horizontal windows
    (DRIFT_WIN_ROWS x the row pitch, half overlapping); in every window the row profile of each strip is cross-correlated with the running
    profile of the strips to its left (shift within +-DRIFT_MAX_PITCH x pitch per step; empty strips carry the last value). The drift
    d(x, y) is the accumulated shift (zero mean per window), interpolated over the frame. Returns (dy callable on arrays, range in px,
    profile sharpness gain) or None."""
    g = np.asarray(crop.convert('L')); ink = (cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, max(15, int(P['BIN_BLOCK_FRAC'] * mh) | 1), P['BIN_C']) > 0).astype(np.uint8)
    vr = cv2.morphologyEx(ink, cv2.MORPH_OPEN, np.ones((max(int(P['VRULE_MIN_LH'] * mh), int(P['VRULE_FRAC'] * H)), 1), np.uint8)); hr = cv2.morphologyEx(ink, cv2.MORPH_OPEN, np.ones((1, max(3, int(P['HRULE_FRAC'] * W))), np.uint8))
    txt = (ink * (1 - cv2.dilate(np.maximum(vr, hr), np.ones((3, 3), np.uint8)))).astype(np.float32)
    pitch = _pitch(lines, mh)
    sw = max(4, int(P['DRIFT_STRIP_LH'] * mh)); ns = W // sw
    if ns < 4: return None
    wh = int(P['DRIFT_WIN_ROWS'] * pitch); wins = list(range(0, max(1, H - wh // 2), max(1, wh // 2))) if wh < H else [0]
    sig = max(1.0, mh / 4); k_ = np.exp(-0.5 * (np.arange(-3 * int(sig), 3 * int(sig) + 1) / sig) ** 2); k_ /= k_.sum()
    prof = np.stack([np.convolve(txt[:, i * sw:(i + 1) * sw].sum(axis=1), k_, mode='same') for i in range(ns)], axis=1)   # H x ns
    mx = max(1, int(P['DRIFT_MAX_PITCH'] * pitch)); D = []; Yc = []; prev = None
    def ncc(a_, b_):
        a_ = a_ - a_.mean(); b_ = b_ - b_.mean(); d_ = float(np.sqrt((a_ * a_).sum() * (b_ * b_).sum())); return float((a_ * b_).sum()) / d_ if d_ > 0 else 0.0
    for y0 in wins:
        y1 = min(H, y0 + wh); pr = prof[y0:y1]; d = np.zeros(ns); ref = None; cur = 0.0; last = None
        tot = pr.sum(axis=0); minink = 0.15 * float(np.median(tot[tot > 0])) if (tot > 0).any() else 1
        for i in range(ns):
            p_ = pr[:, i]
            if p_.sum() < minink: d[i] = cur; continue
            if ref is None: ref = p_.copy(); d[i] = cur; last = i; continue
            # prediction: the previous window's increments (the warp is smooth down the page), corrected to this window's running offset
            c0 = cur + (prev[i] - prev[last]) if prev is not None and last is not None else cur
            best = (-1e18, 0)
            for sft in range(int(round(c0)) - mx, int(round(c0)) + mx + 1):   # p_[y + sft] ~ ref[y]
                a_ = ref[max(0, -sft):len(ref) - max(0, sft)]; b_ = p_[max(0, sft):len(p_) - max(0, -sft)]
                if len(a_) < 0.5 * len(ref): continue
                v = ncc(a_, b_) - P['DRIFT_LAMBDA'] * abs(sft - c0) / mx
                if v > best[0]: best = (v, sft)
            cur = float(best[1]); d[i] = cur; last = i   # the reference stays in the first strip's frame: this is the drift itself
            q_ = np.roll(p_, -int(round(cur))); ref = 0.7 * ref + 0.3 * q_
        prev = d.copy(); D.append(d); Yc.append((y0 + y1) / 2)
    D = np.array(D)
    if len(D) >= 3:   # smooth down the page (median of 3 windows): a window that locked onto the neighbouring row is outvoted
        D = np.array([np.median(D[max(0, j_ - 1):j_ + 2], axis=0) for j_ in range(len(D))])
    D = D - D.mean(axis=1, keepdims=True)
    Yc = np.array(Yc); Xc = (np.arange(ns) + 0.5) * sw
    if DEBUG.get('drift_print'): print('DRIFT pitch', round(pitch, 1), 'sw', sw, '\n' + '\n'.join(f'{int(y_):4d} ' + ' '.join(f'{v:5.1f}' for v in d_) for y_, d_ in zip(Yc, D)))
    rng = float(np.percentile(D, 95) - np.percentile(D, 5)) if D.size else 0.0
    def dy(x, y):
        x = np.asarray(x, dtype=np.float64); y = np.asarray(y, dtype=np.float64)
        if len(Yc) == 1: return np.interp(x, Xc, D[0])
        rows_ = np.stack([np.interp(x, Xc, D[j]) for j in range(len(Yc))], axis=0)   # (nwin, ...)
        yy = np.clip(y, Yc[0], Yc[-1]); j1 = np.clip(np.searchsorted(Yc, yy), 1, len(Yc) - 1); j0 = j1 - 1
        t = (yy - Yc[j0]) / np.maximum(1e-6, Yc[j1] - Yc[j0])
        return np.take_along_axis(rows_, j0[None], 0)[0] * (1 - t) + np.take_along_axis(rows_, j1[None], 0)[0] * t
    gx, gy = np.meshgrid(np.arange(W, dtype=np.float32), np.arange(H, dtype=np.float32))
    my = (gy + dy(gx, gy)).astype(np.float32); st_ = cv2.remap(txt, gx, my, interpolation=cv2.INTER_LINEAR)
    sharp = lambda im_: float((im_.sum(axis=1) ** 2).sum())
    return dy, rng, sharp(st_) / max(1e-6, sharp(txt)), pitch


def chain_field(crop, lines, W, H, mh):
    """23 Nov (Vicent: rows must follow the curved lines across the width; 'measure the drift, anchored on the first-column entries vs the
    right columns'). Column bands from the printed vertical rules, else from the whitespace of the content words. In each band an ENTRY is
    one line's words in that band, with its y at the band's left and right edge (a straight fit through its word centres: a wide label
    column on a curled page is itself tilted). Starting from the band with the most entries, each neighbouring band is linked to the one
    before it: every entry is matched to the nearest entry across the boundary (y at the facing edges; the drift between two neighbouring
    columns is far below half a row), and the offset is the running median of the matched differences down the page. Offsets accumulate
    band to band -> a vertical displacement field (piecewise linear in x through the band edges, linear in y between samples).
    Returns (dy callable, range in px, links) or None."""
    pitch = _pitch(lines, mh)
    g = np.asarray(crop.convert('L')); ink = (cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, max(15, int(P['BIN_BLOCK_FRAC'] * mh) | 1), P['BIN_C']) > 0).astype(np.uint8)
    vr = cv2.morphologyEx(cv2.morphologyEx(ink, cv2.MORPH_CLOSE, np.ones((3, 1), np.uint8)), cv2.MORPH_OPEN, np.ones((max(int(P['VRULE_MIN_LH'] * mh), int(P['VRULE_FRAC'] * H)), 1), np.uint8))
    vp = cv2.dilate(vr, np.ones((1, 7), np.uint8)).mean(axis=0)
    edge = max(P['EDGE_FRAC'] * W, P['EDGE_LH'] * mh)
    seps = [(s_ + e_) / 2 for s_, e_ in _runs(vp >= P['VRULE_MIN']) if edge < (s_ + e_) / 2 < W - edge]
    cw = [w for l in lines for w in (l.get('words') or []) if is_content(w.get('text') or '')]
    if not seps:
        cov = np.zeros(W + 1)
        for w in cw: cov[max(0, int(w['box'][0])):min(W, int(math.ceil(w['box'][2]))) + 1] += 1
        lo = min(w['box'][0] for w in cw) if cw else 0; hi = max(w['box'][2] for w in cw) if cw else W
        seps = [(s_ + e_) / 2 for s_, e_ in _runs(cov <= 0) if e_ - s_ >= P['MIN_GAP_FRAC'] * mh and s_ > lo and e_ < hi]
    xs = [0.0] + sorted(seps) + [float(W)]; nb = len(xs) - 1
    if nb < 2: return None
    ent = [[] for _ in range(nb)]   # (yl, yr, xl, xr)
    for l in lines:
        by = {}
        for w in (l.get('words') or []):   # leader dots count for the line's tilt and reach (they run along its baseline), not as entries
            if not (w.get('text') or '').strip() or (w.get('text') or '').strip() in ('|', '¦'): continue
            cx = (w['box'][0] + w['box'][2]) / 2; b_ = max(0, min(nb - 1, int(np.searchsorted(xs, cx, side='right')) - 1)); by.setdefault(b_, []).append(w)
        for b_, ws in by.items():
            if not any(is_entry(w.get('text') or '') for w in ws): continue
            xc = np.array([(w['box'][0] + w['box'][2]) / 2 for w in ws]); yb = np.array([w['box'][3] for w in ws], dtype=np.float64)
            yc = float(np.mean([(w['box'][1] + w['box'][3]) / 2 for w in ws if is_entry(w.get('text') or '')]))
            if len(ws) >= 2 and xc.max() - xc.min() >= 1.5 * mh: k_ = float(np.polyfit(xc, yb, 1)[0]); tl_ = True   # tilt from the word bottoms (baseline)
            else: k_ = 0.0; tl_ = False
            k_ = max(-0.15, min(0.15, k_)); xm = float(np.mean([(w['box'][0] + w['box'][2]) / 2 for w in ws if is_entry(w.get('text') or '')]))
            ent[b_].append((yc + k_ * (xs[b_] - xm), yc + k_ * (xs[b_ + 1] - xm), float(min(w['box'][0] for w in ws)), float(max(w['box'][2] for w in ws)), tl_, sorted(zip(xc.tolist(), yb.tolist()))))
    if max(len(e) for e in ent) < 5: return None
    anc = int(np.argmax([len(e) for e in ent]))
    Ys = np.arange(0, H + pitch, pitch)   # offset samples down the page
    OFF = {}   # (band, side 0=left 1=right) -> offsets at Ys (relative to the anchor band's left edge)
    NS = max(1, int(P['CHAIN_NSUB']))
    def prof(b_):   # within-band shape, left edge -> NS+1 sub-edges, as a function of y: the increments of the measured lines' baselines
        # (word bottoms, leader dots included) between neighbouring sub-edges, median within +-4 rows, interpolated down the page
        ex = np.linspace(xs[b_], xs[b_ + 1], NS + 1); e_ = [e for e in ent[b_] if e[4]]
        out = np.zeros((NS + 1, len(Ys)))
        if len(e_) < P['CHAIN_TILT_MIN']: return out
        for k in range(NS):
            yy, ii = [], []
            for e in e_:
                px = np.array([q[0] for q in e[5]]); py = np.array([q[1] for q in e[5]])
                lo_, hi_ = px.min(), px.max(); span = ex[k + 1] - ex[k]
                if min(hi_, ex[k + 1]) - max(lo_, ex[k]) < 0.5 * span: continue
                a_, b2 = np.polyfit(px, py, 1) if len(px) >= 2 else (0.0, py.mean())
                # local slope over this sub-band from the points inside it (+ neighbours), else the line's own slope
                m_ = (px >= ex[k] - span) & (px <= ex[k + 1] + span)
                sl = np.polyfit(px[m_], py[m_], 1)[0] if m_.sum() >= 2 and px[m_].max() - px[m_].min() >= 0.5 * span else a_
                yy.append(float(py.mean())); ii.append(float(max(-0.2, min(0.2, sl))) * span)
            if len(ii) >= 2:
                yy = np.array(yy); ii = np.array(ii); o_ = np.argsort(yy); yy, ii = yy[o_], ii[o_]
                sm = np.array([float(np.median(ii[np.abs(yy - y_) <= 4 * pitch])) for y_ in yy]); out[k + 1] = out[k] + np.interp(Ys, yy, sm)
            else: out[k + 1] = out[k]
        return out
    def tilt(b_): return prof(b_)[-1]
    OFF[(anc, 0)] = np.zeros(len(Ys)); OFF[(anc, 1)] = tilt(anc)
    links = []
    for dirn in (1, -1):
        b_ = anc
        while 0 <= b_ + dirn < nb:
            nb_ = b_ + dirn
            if not ent[nb_] or not ent[b_]:
                OFF[(nb_, 0 if dirn == 1 else 1)] = OFF[(b_, 1 if dirn == 1 else 0)]; t_ = tilt(nb_)
                OFF[(nb_, 1 if dirn == 1 else 0)] = OFF[(nb_, 0 if dirn == 1 else 1)] + (t_ if dirn == 1 else -t_); b_ = nb_; continue
            # facing edges: b_'s right edge with nb_'s left edge (dirn 1), or b_'s left edge with nb_'s right edge (dirn -1)
            # reference = the nearest band already linked that is well filled (a sparse band of a few dittos links poorly)
            rb = b_
            while rb != anc and len(ent[rb]) < 0.5 * len(ent[anc]): rb -= dirn
            ya = np.array([e[1] if dirn == 1 else e[0] for e in ent[rb]]); yb = np.array([e[0] if dirn == 1 else e[1] for e in ent[nb_]])
            base = OFF[(rb, 1 if dirn == 1 else 0)]
            dif = []
            for y_ in yb:
                j_ = int(np.argmin(np.abs(ya - y_))); d_ = y_ - ya[j_]
                if abs(d_) <= P['CHAIN_MAX_PITCH'] * pitch: dif.append(((y_ + ya[j_]) / 2, d_))
            if len(dif) < 3: rel = np.zeros(len(Ys))
            else:
                dy_ = np.array(dif)
                rel = np.array([float(np.median(dy_[np.abs(dy_[:, 0] - y_) <= 4 * pitch, 1])) if (np.abs(dy_[:, 0] - y_) <= 4 * pitch).sum() >= 2 else float(np.median(dy_[:, 1])) for y_ in Ys])
            links.append((b_, nb_, len(dif), round(float(np.median(rel)), 1)))
            OFF[(nb_, 0 if dirn == 1 else 1)] = base + rel; t_ = tilt(nb_)
            OFF[(nb_, 1 if dirn == 1 else 0)] = OFF[(nb_, 0 if dirn == 1 else 1)] + (t_ if dirn == 1 else -t_)
            b_ = nb_
    if DEBUG.get('drift_print'): print('CHAIN xs', [int(v) for v in xs], 'anc', anc, 'n', [len(e) for e in ent], 'measured_tilt', [sum(1 for e in E if e[4]) for E in ent]); [print('  band', b_, 'L', np.round(OFF[(b_, 0)][::4], 1).tolist(), 'R', np.round(OFF[(b_, 1)][::4], 1).tolist()) for b_ in range(nb)]
    XP = []; VP = []
    for b_ in range(nb):
        pr_ = prof(b_); ex = np.linspace(xs[b_], xs[b_ + 1], NS + 1)
        for k in range(NS + 1):
            XP.append(ex[k] + (0.01 if k == 0 else (-0.01 if k == NS else 0.0))); VP.append(OFF[(b_, 0)] + pr_[k] if k < NS else OFF[(b_, 1)])
    XP = np.array(XP); VP = np.array(VP)   # (2nb, nY)
    VP = VP - VP.mean()
    rng = float(VP.max() - VP.min())
    def dy(x, y):
        x = np.asarray(x, dtype=np.float64); y = np.asarray(y, dtype=np.float64)
        yy = np.clip(y, Ys[0], Ys[-1]); j1 = np.clip(np.searchsorted(Ys, yy), 1, len(Ys) - 1); j0 = j1 - 1; t = (yy - Ys[j0]) / np.maximum(1e-6, Ys[j1] - Ys[j0])
        out = np.zeros(np.broadcast(x, y).shape)
        xb = np.broadcast_to(x, out.shape); flat_x = xb.ravel(); fj0 = np.broadcast_to(j0, out.shape).ravel(); fj1 = np.broadcast_to(j1, out.shape).ravel(); ft = np.broadcast_to(t, out.shape).ravel()
        # interpolate in x for every needed y-sample column
        ux = np.unique(np.concatenate([fj0, fj1]))
        cols = {j_: np.interp(flat_x, XP, VP[:, j_]) for j_ in ux}
        v = np.array([cols[a][i] * (1 - tt) + cols[b][i] * tt for i, (a, b, tt) in enumerate(zip(fj0, fj1, ft))]) if flat_x.size < 5000 else None
        if v is None:
            v = np.zeros(flat_x.size)
            for j_ in ux:
                m0 = fj0 == j_; v[m0] += cols[j_][m0] * (1 - ft[m0]); m1 = fj1 == j_; v[m1] += cols[j_][m1] * ft[m1]
        return v.reshape(out.shape)
    return dy, rng, links, pitch


def _build_dw(crop, lines, W, H, qwen_k=None):
    """DEWARP gate (Vicent, 22 Nov): when the median baseline sagitta exceeds CURVE_MIN line heights, fit a smooth vertical displacement
    field dy(x, y) = sum a_jk x^j y^k (j = 1..DW_DEG_X, k = 0..DW_DEG_Y, normalised coords) by least squares so that every baseline becomes
    straight (one free level per line), resample the crop (cv2.remap), fit the matrix in the straightened frame and map the grid back:
    cells become polygons whose horizontal edges follow the page curvature. Below the gate the crop is used as it is (identical grid)."""
    hs = sorted(l['box'][3] - l['box'][1] for l in lines) or [10]; mh = max(6.0, float(hs[len(hs) // 2]))
    cv_, n_ = curvature(lines, W, mh)
    g0_ = np.asarray(crop.convert('L')); ink0_ = (cv2.adaptiveThreshold(g0_, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, max(15, int(P['BIN_BLOCK_FRAC'] * mh) | 1), P['BIN_C']) > 0).astype(np.uint8)
    ink0_ = cv2.warpAffine(ink0_, cv2.getRotationMatrix2D((W / 2, H / 2), _slant(ink0_), 1.0), (W, H), flags=cv2.INTER_NEAREST)
    hr0_ = cv2.morphologyEx(cv2.morphologyEx(ink0_, cv2.MORPH_CLOSE, np.ones((1, 3), np.uint8)), cv2.MORPH_OPEN, np.ones((1, max(3, int(P['HRULE_FRAC'] * W))), np.uint8))
    vr0_ = cv2.morphologyEx(cv2.morphologyEx(ink0_, cv2.MORPH_CLOSE, np.ones((3, 1), np.uint8)), cv2.MORPH_OPEN, np.ones((max(int(P['VRULE_MIN_LH'] * mh), int(P['VRULE_FRAC'] * H)), 1), np.uint8))
    if _lattice(hr0_, vr0_, mh, W, H) is not None:   # a ruled lattice is its own grid: no dewarp (resampling would bend the rules it is read from)
        cells, inf = _build_one(crop, lines, W, H, qwen_k); inf.update(curvature=round(cv_, 3), dewarped=False); return cells, inf
    if P['DW_MODE'] == 'chain':
        cf = chain_field(crop, lines, W, H, mh)
        if cf is None or cf[1] < P['DRIFT_MIN_LH'] * mh:
            cells, inf = _build_one(crop, lines, W, H, qwen_k); inf.update(curvature=round(cv_, 3), dewarped=False, drift_lh=round(cf[1] / mh, 2) if cf else None); return cells, inf
        return _dewarp_fit(crop, lines, W, H, qwen_k, cf[0], mh, dict(curvature=round(cv_, 3), drift_lh=round(cf[1] / mh, 2), chain_links=cf[2]))
    if P['DW_MODE'] == 'drift' and cv_ < P['CURVE_MIN']:   # 23 Nov: the image-measured drift field decides (the PERO baselines in our ALTO are flat: no curvature evidence)
        dfr = drift_field(crop, lines, W, H, mh)
        if dfr is None or dfr[1] < P['DRIFT_MIN_LH'] * mh or dfr[2] < P['DRIFT_SHARP']:
            cells, inf = _build_one(crop, lines, W, H, qwen_k); inf.update(curvature=round(cv_, 3), dewarped=False, drift_lh=round(dfr[1] / mh, 2) if dfr else None, drift_sharp=round(dfr[2], 3) if dfr else None); return cells, inf
        return _dewarp_fit(crop, lines, W, H, qwen_k, dfr[0], mh, dict(curvature=round(cv_, 3), drift_lh=round(dfr[1] / mh, 2), drift_sharp=round(dfr[2], 3)))
    if cv_ < P['CURVE_MIN'] and P['DW_MODE'] != 'drift':
        cells, inf = _build_one(crop, lines, W, H, qwen_k); inf['curvature'] = round(cv_, 3); inf['dewarped'] = False; return cells, inf
    # 23 Nov: the field is fitted on each PERO LINE's own baseline (its own free level), not on rows clustered by y: on a strongly warped page
    # a y-cluster mixes the label of one row with the numbers of the next, and the field learns the wrong drift
    L = [pts for pts in _line_points(lines) if max(p_[0] for p_ in pts) - min(p_[0] for p_ in pts) >= P['DW_LINE_MIN_LH'] * mh] if P['DW_LINES'] else _row_points(lines, mh)
    rows_ = []; rhs = []; ln = 0
    nx = lambda x: x / max(1.0, W); ny = lambda y: y / max(1.0, H)
    terms = [(j, k) for j in range(1, P['DW_DEG_X'] + 1) for k in range(0, P['DW_DEG_Y'] + 1)]
    for i, pts in enumerate(L):
        for x, y in pts:
            r = np.zeros(len(terms) + len(L)); r[:len(terms)] = [nx(x) ** j * ny(y) ** k for j, k in terms]; r[len(terms) + i] = 1.0; rows_.append(r); rhs.append(ny(y))
    A = np.array(rows_); b = np.array(rhs); sol, *_ = np.linalg.lstsq(A, b, rcond=None); a = sol[:len(terms)]
    # straightening gain: baseline residual with the field vs with one global slope (+ the same free level per line)
    rms_f = float(np.sqrt(np.mean((A @ sol - b) ** 2))) * H
    j1 = [t for t, (j, k) in enumerate(terms) if (j, k) == (1, 0)]; A0 = np.hstack([A[:, j1], A[:, len(terms):]]); s0, *_ = np.linalg.lstsq(A0, b, rcond=None)
    rms_0 = float(np.sqrt(np.mean((A0 @ s0 - b) ** 2))) * H; gain = rms_f / max(1e-6, rms_0)
    def dy(x, y):   # displacement in pixels at (x, y) (arrays ok); evaluated inside the frame only and bounded (no wild extrapolation)
        X = np.clip(np.asarray(x, dtype=np.float64), 0, W) / max(1.0, W); Y = np.clip(np.asarray(y, dtype=np.float64), 0, H) / max(1.0, H)
        return np.clip(sum(a[t] * X ** j * Y ** k for t, (j, k) in enumerate(terms)) * H, -P['DW_MAX_LH'] * mh, P['DW_MAX_LH'] * mh)
    return _dewarp_fit(crop, lines, W, H, qwen_k, dy, mh, dict(curvature=round(cv_, 3), curvature_lines=n_, dw_terms=len(terms), dewarp_gain=round(gain, 3), rms_px=[round(rms_0, 2), round(rms_f, 2)]), poly_gain=gain)


def _dewarp_fit(crop, lines, W, H, qwen_k, dy, mh, extra, poly_gain=None):
    """resample the crop with the displacement field dy (straight frame (x, y') samples the page at y' + dy), fit there, map the grid back"""
    gx, gy = np.meshgrid(np.arange(W, dtype=np.float32), np.arange(H, dtype=np.float32))
    my = (gy + dy(gx, gy)).astype(np.float32)   # straight frame (x, y') samples the page at (x, y' + dy(x, y'))
    img = np.asarray(crop.convert('RGB')); dw = cv2.remap(img, gx, my, interpolation=cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE)
    from PIL import Image as _I
    dcrop = _I.fromarray(dw)
    if DEBUG.get('dw_save'): dcrop.save(DEBUG['dw_save'])
    def fwd(b_):   # page box -> straight-frame box (y' = y - dy(x, y), 3 x-samples)
        xs3 = [b_[0], (b_[0] + b_[2]) / 2, b_[2]]; ys_ = [b_[1] - float(dy(x, b_[1])) for x in xs3] + [b_[3] - float(dy(x, b_[3])) for x in xs3]
        return [b_[0], min(ys_), b_[2], max(ys_)]
    dl = [dict(l, box=fwd(l['box']), baseline=[], words=[dict(w, box=fwd(w['box']), _orig=w.get('_orig', w)) for w in (l.get('words') or [])]) for l in lines]
    flat_cells, flat_inf = _build_one(crop, lines, W, H, qwen_k)
    try: cells, inf = _build_one(dcrop, dl, W, H, qwen_k, straight=poly_gain is None)   # the drift field already holds the slant
    except Exception as e_: cells, inf = None, dict(note='dewarp failed: ' + repr(e_)[:120])
    # 23 Nov: keep the dewarped fit when the field really straightens the text lines (baseline residual <= DW_GAIN x the residual with one
    # global slope); otherwise the flat fit, unchanged (the ink-cut comparison across two frames rejected a clearly better straightening)
    if cells is None or flat_cells is None or (poly_gain is not None and poly_gain > P['DW_GAIN']):
        if flat_inf is not None: flat_inf.update(extra, dewarped=False, dewarp_tried=True, dewarp_ink_cut=inf.get('ink_cut') if inf else None)
        return flat_cells, flat_inf
    step = max(4.0, P['DW_STEP_FRAC'] * W)
    def back(poly):   # straight-frame polygon -> page polygon, horizontal edges densified so they follow the curvature
        out = []
        for (x0, y0), (x1, y1) in zip(poly, poly[1:] + poly[:1]):
            n = max(1, int(abs(x1 - x0) / step))
            for t in range(n):
                x = x0 + (x1 - x0) * t / n; y = y0 + (y1 - y0) * t / n; out.append([round(x, 1), round(y + float(dy(x, y)), 1)])
        return out
    for c in cells:
        c['polygon'] = back(c['polygon']); xs_ = [p_[0] for p_ in c['polygon']]; ys_ = [p_[1] for p_ in c['polygon']]; c['bbox'] = [min(xs_), min(ys_), max(xs_), max(ys_)]
    inf.update(extra, dewarped=True)
    return cells, inf
