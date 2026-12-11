# source: archAIc printed-docs pipeline, runners/bne/table_pass.py, copied verbatim
"""21 Nov (Vicent, approved plan; TEST ONLY until signed off): table blocks of a shard -> cells, read by Qwen per cell. venv: qwen_vllm.
Run by run_bne4 (TABLES=1) after the layout fix and BEFORE qwen_lines; qwen_lines skips lines inside TextBlock TYPE="table_cell".
Per page, per TextBlock TYPE="table" with >= T_MIN_LINES lines:
  1. zero-shot TATR (tatr_service, TATR_URL) on the block crop -> column separators (midline between adjacent columns), header box, spanning cells;
  2. baseline grid (table_grid.build, BORDER=crop): BODY rows = PERO lines sharing a baseline band, every line split at the column separators by
     word boxes, each segment one cell; NO wrap merging (Vicent: in BNE bodies a cell is exactly one line); spans / multi-row cells only from
     TATR's header band (spanning cells inside its column-header box). Orphan body rows (one cell filled, the rest empty) are counted.
  3. Qwen3-VL per non-empty cell (crop = cell polygon bbox widened to its words, short instruction, JSON text+ditto, WC = min exp(logprob)/word);
  4. the table TextBlock is replaced in place by cell TextBlocks TYPE="table_cell" ID tcell_r<row>_c<col> (prefixed t<k>_ when a page has more
     than one table) with one TextLine each (cell polygon); Strings = Qwen words (PERO word boxes when the counts match, else spread over the
     PERO span), PERO's cell text kept as ALTERNATIVE PURPOSE="pero" when it differs; header spans TAGREFS TBL_span_r<rs>_c<cs>.
21 Nov (Vicent, PRODUCTION): TABLE_TEXT=line (default) = method A: no Qwen call at all; the cell Strings are the production line read's own
String elements (Qwen CONTENT, WC, ALTERNATIVEs incl. abbreviation expansions), moved into the cell of the column holding most of their width.
Run by run_bne4 AFTER qwen_lines + abbr_pass; abbr_expansions.jsonl line_id/word_idx are remapped to the cell lines (orig_line_id/orig_word_idx kept);
a cell line gets PROCESSINGREFS="proc_pero" when any of its source lines had it; <od>/table_line_map.jsonl maps every moved String
(orig line, index) -> (cell line, index). A block whose cells would not hold every String of the block is left untouched (fallback_word_loss).
TABLE_TEXT=cell = the per-cell Qwen read below (kept, not called in production).
Fallback to the per-line path (block left untouched) when TATR gives < 2 columns, the grid has no body rows, or > CELL_FAIL_MAX of the cell reads fail.
Writes <od>/table_stats.json and <od>/table_cells.jsonl. Usage: table_pass.py <shard_dir> --parquet <p> --theme <t>"""
import sys, os, re, io, json, math, time, glob, argparse, collections, urllib.request
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path[:0] = [HERE, os.path.join(HERE, '..', '..', 'models', 'bne'), os.path.join(os.path.join(HERE, '..', '..', 'models', 'bne'), 'services')]
from lxml import etree as ET
from vllm import SamplingParams
from vllm.sampling_params import StructuredOutputsParams
from vllm_client import ServiceLLM
from img_safe import open_rgb
import table_grid as TG
import table_matrix as TM
TABLE_GRID = os.environ.get('TABLE_GRID', 'matrix')   # 23 Nov (Vicent): 'matrix' = table_matrix.build (straight-line matrix fit); 'grid' = table_grid (A1C)
for _k in list(TM.P):
    if os.environ.get('TM_' + _k) is not None: TM.P[_k] = type(TM.P[_k])(os.environ['TM_' + _k])
QPROMPT = ('This image is a printed table; each blue box is one detected text line. Count the columns of the table body (the data rows), and give the '
           'x-positions of the boundaries between adjacent columns, from left to right, on a 0-1000 scale of the image width. A run of leader dots '
           'belongs to the column on its left; it is not a column. Answer only with JSON of the form {"columns": <number>, "boundaries": [<x>, ...]} '
           'with columns-1 boundaries.')
QRE = r'\{"columns": ([1-9]|[1-3][0-9]), "boundaries": \[([0-9]{1,4}(, [0-9]{1,4}){0,38})?\]\}'
_QLLM = [None]
def qwen_cols(crop, L):
    """Qwen3-VL column count for the matrix fit (a PRIOR only: image evidence overrides it): crop with the text-line boxes drawn, constrained JSON"""
    from PIL import ImageDraw
    if _QLLM[0] is None: _QLLM[0] = ServiceLLM(os.environ.get('SERVICE_URL', 'http://127.0.0.1:8300'), MODEL, conc=4)
    c = crop.convert('RGB').copy(); d = ImageDraw.Draw(c)
    for l in L: d.rectangle(l['box'], outline=(0, 90, 255), width=max(1, int(2 * max(c.size) / 1600)))
    s_ = min(1.0, 1600 / max(c.size)); c = c.resize((max(1, round(c.width * s_)), max(1, round(c.height * s_)))) if s_ < 1 else c
    o = _QLLM[0].chat([[{'role': 'user', 'content': [{'type': 'image_pil', 'image_pil': c}, {'type': 'text', 'text': QPROMPT}]}]],
                      [SamplingParams(temperature=0.0, max_tokens=300, structured_outputs=StructuredOutputsParams(regex=QRE))])[0]
    st['qwen_col_calls'] += 1; st['qwen_col_tokens_in'] += len(o.prompt_token_ids or [])
    try: return int(json.loads(o.outputs[0].text)['columns'])
    except Exception: return None
for _k in list(TG.PARAMS):   # 22 Nov: grid parameters can be overridden per run (TG_<NAME>=value), e.g. for DRY tests / re-grids
    if os.environ.get('TG_' + _k) is not None: TG.PARAMS[_k] = type(TG.PARAMS[_k])(os.environ['TG_' + _k])
TIGHT = int(os.environ.get('TABLE_TIGHT', '1'))


def _text_ink(crop, L):
    import numpy as np, cv2
    hs = sorted(l['box'][3] - l['box'][1] for l in L) or [10]; mh = max(6.0, float(hs[len(hs) // 2])); g = np.asarray(crop.convert('L')); H_, W_ = g.shape
    ink = (cv2.adaptiveThreshold(g, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C, cv2.THRESH_BINARY_INV, max(15, int(1.5 * mh) | 1), 12) > 0).astype(np.uint8)
    vr = cv2.morphologyEx(ink, cv2.MORPH_OPEN, np.ones((max(int(2.5 * mh), int(0.05 * H_)), 1), np.uint8)); hr = cv2.morphologyEx(ink, cv2.MORPH_OPEN, np.ones((1, max(3, int(0.06 * W_))), np.uint8))
    return ink * (1 - cv2.dilate(np.maximum(vr, hr), np.ones((3, 3), np.uint8)))


def _ink_box(ink, b):
    """the word box shrunk to the text ink inside it (never grown); None when it holds no ink or would shrink to a sliver"""
    import numpy as np
    H_, W_ = ink.shape; x0, y0, x1, y1 = max(0, int(b[0])), max(0, int(b[1])), min(W_, int(np.ceil(b[2]))), min(H_, int(np.ceil(b[3])))
    if x1 - x0 < 2 or y1 - y0 < 2: return None
    sub = ink[y0:y1, x0:x1]
    if sub.sum() < 3: return None
    rr = np.where(sub.sum(axis=1) > 0)[0]; cc = np.where(sub.sum(axis=0) > 0)[0]
    nb = [float(x0 + cc[0]), float(y0 + rr[0]), float(x0 + cc[-1] + 1), float(y0 + rr[-1] + 1)]
    if nb[3] - nb[1] < 0.25 * (b[3] - b[1]) and nb[3] - nb[1] < 3: return None
    return nb


T_MIN_LINES = int(os.environ.get('T_MIN_LINES', '20')); CELL_FAIL_MAX = float(os.environ.get('CELL_FAIL_MAX', '0.02'))
BOOK_K = json.load(open(os.environ['TABLE_BOOK_K'])) if os.environ.get('TABLE_BOOK_K') and os.path.exists(os.environ['TABLE_BOOK_K']) else {}   # 27 Nov: Gipuzkoa only
BOOK_GATE_MULTI = float(os.environ.get('BOOK_GATE_MULTI', '0.5')); BOOK_GATE_LPR = float(os.environ.get('BOOK_GATE_LPR', '8')); BOOK_PAD = float(os.environ.get('BOOK_PAD', '1.1')); BOOK_GATE_FREE = float(os.environ.get('BOOK_GATE_FREE', '0.5'))
def _book_of(key):   # the page's book template {k, seps} from TABLE_BOOK_K (key = <COLL>__<BOOK>__<folio>[__L|R]); None when the book has none
    _p = key.split('__'); _bk = BOOK_K.get(_p[1]) if len(_p) >= 3 else None
    _bk = _bk if isinstance(_bk, dict) else ({'k': _bk} if _bk else None)
    if not _bk or not _bk.get('k'): return None
    return dict(k=int(_bk['k']), seps=_bk.get('seps') if len(_bk.get('seps') or []) == int(_bk['k']) - 1 else None, b_px=_bk.get('b_px'))
TATR_URL = os.environ.get('TATR_URL', 'http://127.0.0.1:8601/table'); MODEL = 'Qwen/Qwen3-VL-8B-Instruct'
TABLE_TEXT = os.environ.get('TABLE_TEXT', 'line'); assert TABLE_TEXT in ('line', 'cell'), TABLE_TEXT
# 26 Nov (Gipuzkoa): TABLE_PER_LINE=1 -> a cell keeps ONE TEXTLINE PER SOURCE LINE (its own polygon / baseline / Strings; a line split over several cells is clipped to
# the cell's x-range) instead of one fused TextLine per cell (BNE cells are single-line, Gipuzkoa cells hold several lines). BNE: unset = unchanged.
TABLE_PER_LINE = os.environ.get('TABLE_PER_LINE') == '1'
def _clip_x(pts, x0, x1):   # Sutherland-Hodgman against x >= x0 and x <= x1
    def cut(P, keep, xc):
        out = []
        for i, a in enumerate(P):
            b_ = P[(i + 1) % len(P)]; ia, ib = keep(a), keep(b_)
            if ia: out.append(a)
            if ia != ib and b_[0] != a[0]: t = (xc - a[0]) / (b_[0] - a[0]); out.append((xc, a[1] + t * (b_[1] - a[1])))
        return out
    P = cut(list(pts), lambda p: p[0] >= x0, x0)
    return cut(P, lambda p: p[0] <= x1, x1) if P else []
def _clip_bl(pts, x0, x1):   # a left-to-right polyline cut to [x0, x1] with interpolated ends
    xs = [p[0] for p in pts]; ys = [p[1] for p in pts]; a, b_ = max(x0, min(xs)), min(x1, max(xs))
    if b_ - a < 1: return [(x0, ys[0]), (max(x1, x0 + 1), ys[-1])]
    import numpy as _n
    return [(a, float(_n.interp(a, xs, ys)))] + [p for p in pts if a < p[0] < b_] + [(b_, float(_n.interp(b_, xs, ys)))]

def _per_line_cell(cb, cid, wsr, T, ns, remap, recs, st):
    groups = collections.OrderedDict()
    for q in wsr: groups.setdefault(id(q['line']), (q['line'], []))[1].append(q)
    order = sorted(groups.values(), key=lambda g: (float(g[0].get('VPOS')), float(g[0].get('HPOS'))))
    for gi, (ln, ws_) in enumerate(order):
        ws_ = sorted(ws_, key=lambda q: q['idx']); tid = cid.replace('tcell_', 'tline_', 1) + (f'_l{gi + 1}' if len(order) > 1 else '')
        full = len(ws_) == len(ln.findall(ns + 'String')); sh_ = ln.find(f'{ns}Shape/{ns}Polygon')
        lx, ly, lw, lh = (float(ln.get(a)) for a in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT'))
        pts = [tuple(map(float, p_.split(','))) for p_ in sh_.get('POINTS').split()] if sh_ is not None and sh_.get('POINTS') else [(lx, ly), (lx + lw, ly), (lx + lw, ly + lh), (lx, ly + lh)]
        bl = (ln.get('BASELINE') or '').strip(); blp = [tuple(map(float, p_.split(','))) for p_ in bl.split() if ',' in p_]
        if not full:   # the line's words are split over several cells: its geometry is clipped to this cell's share of the line
            ux0 = min(float(q['el'].get('HPOS')) for q in ws_); ux1 = max(float(q['el'].get('HPOS')) + float(q['el'].get('WIDTH')) for q in ws_)
            c_ = _clip_x(pts, ux0, ux1); pts = c_ if len(c_) >= 3 else [(ux0, ly), (ux1, ly), (ux1, ly + lh), (ux0, ly + lh)]
            if len(blp) >= 2: blp = _clip_bl(blp, ux0, ux1)
            st['lines_clipped'] += 1
        xs_ = [p_[0] for p_ in pts]; ys_ = [p_[1] for p_ in pts]; x0_, y0_, x1_, y1_ = int(min(xs_)), int(min(ys_)), int(max(xs_)), int(max(ys_))
        tl = ET.SubElement(cb, ns + 'TextLine', ID=tid, HPOS=str(x0_), VPOS=str(y0_), WIDTH=str(max(1, x1_ - x0_)), HEIGHT=str(max(1, y1_ - y0_)),
                           BASELINE=(' '.join(f'{int(x)},{int(y)}' for x, y in blp) if len(blp) >= 2 else (bl or str(y1_))))
        if ln.get('PROCESSINGREFS'): tl.set('PROCESSINGREFS', ln.get('PROCESSINGREFS'))
        sh2 = ET.SubElement(tl, ns + 'Shape'); ET.SubElement(sh2, ns + 'Polygon', POINTS=' '.join(f'{int(x)},{int(y)}' for x, y in pts))
        for n_, q in enumerate(ws_):
            if q.get('tight'):
                o_ = [float(q['el'].get(k_)) for k_ in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')]; X, Y = T['x'], T['y']
                nx0 = max(o_[0], round(q['box'][0] + X)); ny0 = max(o_[1], round(q['box'][1] + Y)); nx1 = min(o_[0] + o_[2], round(q['box'][2] + X)); ny1 = min(o_[1] + o_[3], round(q['box'][3] + Y))
                if nx1 > nx0 and ny1 > ny0: q['el'].set('HPOS', str(int(nx0))); q['el'].set('VPOS', str(int(ny0))); q['el'].set('WIDTH', str(int(nx1 - nx0))); q['el'].set('HEIGHT', str(int(ny1 - ny0)))
            tl.append(q['el']); remap[(T['key'], ln.get('ID'), q['idx'])] = (tid, n_)
        st['hyp_dropped'] += sum(1 for e_ in ln if qn(e_) == 'HYP'); st['cell_textlines'] += 1
    st['cells_with_text'] += 1
    recs.append(dict(page=T['key'], cell=cid, text=' '.join(q['text'] for q in wsr), source_lines=sorted({q['line'].get('ID') for q in wsr})))
if TABLE_TEXT == 'cell': llm = ServiceLLM(os.environ.get('SERVICE_URL', 'http://127.0.0.1:8300'), MODEL, conc=int(os.environ.get('SERVICE_CONC', '64'))); TOK = llm.get_tokenizer()
INSTR = 'Table cell. Reader: "{pero}". Transcribe it exactly. JSON {{"text":"...","ditto":"no"}}; ditto "yes" only if the cell is just a repetition mark.'
_S = r'"([^"\\\n]|\\["\\/bfnrt])*"'; CELL_RE = r'\{[ ]?"text"[ ]?:[ ]?' + _S + r'[ ]?,[ ]?"ditto"[ ]?:[ ]?"(yes|no)"[ ]?\}'
qn = lambda e: e.tag.split('}')[-1]
ap = argparse.ArgumentParser(); ap.add_argument('od'); ap.add_argument('--parquet'); ap.add_argument('--theme'); ap.add_argument('--images'); A = ap.parse_args()
st = collections.Counter(); t0 = time.time(); recs = []


def tatr(crop, pid):
    b = io.BytesIO(); crop.save(b, 'PNG'); last = None
    for k in range(4):
        try: return json.load(urllib.request.urlopen(urllib.request.Request(TATR_URL, data=b.getvalue(), headers={'X-Page-Id': pid}), timeout=300))['dets']
        except Exception as e: last = e; time.sleep(3 * (k + 1))
    raise RuntimeError(f'tatr down: {last!r}')


def pieces(c):
    ids = list(c.token_ids); prev = ''; out = []
    for n, (tid, lp) in enumerate(zip(ids, c.logprobs or [])):
        cur = TOK.decode(ids[:n + 1], skip_special_tokens=True); out.append((cur[len(prev):], float(lp[tid].logprob) if lp and tid in lp else 0.0)); prev = cur
    return out


def parse(c):
    d = json.loads(c.text); m = re.search(r'"text"\s*:\s*"', c.text); s0 = m.end(); s1 = s0 + len(json.dumps(d['text'], ensure_ascii=False)) - 2
    spans = []; pos = 0
    for p_, lp in pieces(c): spans.append((pos, pos + len(p_), lp)); pos += len(p_)
    ws = []
    for m2 in re.finditer(r'\S+', c.text[s0:s1]):
        a, b = s0 + m2.start(), s0 + m2.end(); lps = [lp for x, y, lp in spans if x < b and y > a]
        ws.append((json.loads('"' + m2.group(0) + '"') if '\\' in m2.group(0) else m2.group(0), round(min(math.exp(v) for v in lps), 4) if lps else 0.0))
    return d['text'], d['ditto'] == 'yes', ws


files = {os.path.basename(f)[:-9]: f for f in sorted(glob.glob(f'{A.od}/*.alto.xml'))}
plan = {}
for key, f in files.items():
    root = ET.parse(f).getroot()
    tb = [b for b in root.iter() if qn(b) == 'TextBlock' and (b.get('TYPE') or '') == 'table' and sum(1 for x in b if qn(x) == 'TextLine') >= T_MIN_LINES]
    if tb: plan[key] = len(tb)
st['pages_with_tables'] = len(plan); st['table_blocks'] = sum(plan.values())
import pyarrow.parquet as pq
def _pages():   # (key, image bytes): from the shard parquet, or (24 Nov, image-folder jobs) from --images <dir>/<key>.<jpg|png|tif>
    if A.images:
        for key in plan:
            fs = [f for f in glob.glob(f'{A.images}/{key}.*') if f.lower().endswith(('.jpg', '.jpeg', '.png', '.tif', '.tiff'))]
            if fs: yield key, open(fs[0], 'rb').read()
        return
    pf = pq.ParquetFile(A.parquet)
    for rg in range(pf.num_row_groups):
        for r in pf.read_row_group(rg, columns=['image', 'issue_uuid', 'page']).to_pylist():
            yield f"{A.theme}__{r['issue_uuid']}__p{int(r['page']):04d}", r['image']['bytes']
GRID2 = json.load(open(os.environ['BG_OVERRIDE'])) if os.environ.get('BG_OVERRIDE') else {}   # 1 Dec: per page grids from gipu/grid2.py (Gipuzkoa); BNE never sets it
BOOK_FRAME = os.environ.get('TABLE_BOOK_FRAME', '1') == '1'; BOOK_GRID = os.environ.get('BOOK_GRID', '1') == '1'; BOOK_GRID_PAD = float(os.environ.get('BOOK_GRID_PAD', '0.12'))   # only with a book template (TABLE_BOOK_K): BNE never reaches it
def _book_bottom(im, x, y, w, h, root, ns):
    """30 Nov (Vicent, cell-IoU test): a pre-printed book's cells are the ruled area -- the block (the text's extent) stops at the last
    handwriting, the ruling goes on to the frame's foot. The block's height is extended to where the printed vertical rules through its body
    end (median over the rules, each followed down within +-12 px, gaps < 40 px bridged); never past a closing block below the table."""
    import numpy as _np, cv2 as _cv
    g_ = _np.asarray(im.convert('L')); H_, W_ = g_.shape; x0_, x1_ = max(0, x), min(W_, x + w)
    if x1_ - x0_ < 20 or h < 20: return h
    vr_ = _cv.morphologyEx((g_[:, x0_:x1_] < 128).astype(_np.uint8), _cv.MORPH_OPEN, _np.ones((max(40, H_ // 25), 1), _np.uint8))
    prof_ = vr_[y:y + h].mean(axis=0); cols_ = []; s_ = None
    for i_, v_ in enumerate(list(prof_ >= 0.5) + [False]):
        if v_ and s_ is None: s_ = i_
        if not v_ and s_ is not None: cols_.append((s_ + i_) // 2); s_ = None
    if len(cols_) < 2: return h
    bots_ = []
    for c_ in cols_:
        band_ = vr_[:, max(0, c_ - 12):c_ + 13].max(axis=1); yy_ = y + h; gap_ = 0
        while yy_ < H_ and gap_ < 40: gap_ = 0 if band_[yy_] else gap_ + 1; yy_ += 1
        bots_.append(yy_ - gap_)
    yb_ = int(_np.median(bots_))
    for ob in root.iter(ns + 'TextBlock'):
        if (ob.get('ID') or '').startswith('closing_block') and y + 0.5 * h < float(ob.get('VPOS')) < yb_: yb_ = int(float(ob.get('VPOS'))) - 2
    return max(h, min(H_ - y, yb_ - y))
jobs = []; tables = []; retyped = {}
if True:
    VLMN = {}
    if BOOK_K and BOOK_GRID and os.environ.get('BOOK_VLM', '1') == '1' and A.images:   # 30 Nov: the 8B's entry list per page (cached), before the grids
        import vlm_entries
        from PIL import Image as _VI
        def _ld(k_):
            fs_ = [f for f in glob.glob(f'{A.images}/{k_}.*') if f.lower().endswith(('.jpg', '.jpeg', '.png', '.tif', '.tiff'))]
            return lambda: _VI.open(fs_[0])
        VLMN = vlm_entries.counts({k_: _ld(k_) for k_ in plan}); st['vlm_pages'] = sum(1 for v in VLMN.values() if v is not None)
    for key, _bytes in _pages():
        if key not in plan: continue
        im, _f, _t = open_rgb(_bytes, key); tree = ET.parse(files[key]); root = tree.getroot(); ns = root.tag.split('}')[0] + '}'
        blocks = [b for b in root.iter(ns + 'TextBlock') if (b.get('TYPE') or '') == 'table' and len(b.findall(ns + 'TextLine')) >= T_MIN_LINES]
        nblk_ = len(blocks)
        for k, b in enumerate(blocks):
            x, y, w, h = (int(float(b.get(a))) for a in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT'))
            _bk = _book_of(key) if BOOK_K else None
            if (_bk or (BOOK_K and BOOK_GRID)) and BOOK_FRAME: h = _book_bottom(im, x, y, w, h, root, ns); st['book_frame_bottom'] += 1
            if BOOK_K and BOOK_GRID:   # 30 Nov (cell-IoU test): a closing formula written inside the frame (no habiendo ... lo firmo ...) and every
                # line below it are not the table: they leave the block as a closing block before the grid is built (book_closing.py)
                import book_closing as BC_
                _own = b.findall(ns + 'TextLine'); _yc = BC_.closing_top(im, x, y, w, h, _own, ns)
                if _yc is not None:
                    _ye = BC_.closing_end(im, x, y, w, h, _own, ns, _yc)   # a new month's entries below the closing stay in the table
                    _mv = [tl for tl in _own if float(tl.get('VPOS')) + float(tl.get('HEIGHT')) / 2 >= _yc and (_ye is None or float(tl.get('VPOS')) + float(tl.get('HEIGHT')) / 2 < _ye)]
                    if _mv:
                        _bx = [min(float(t.get('HPOS')) for t in _mv), min(float(t.get('VPOS')) for t in _mv), max(float(t.get('HPOS')) + float(t.get('WIDTH')) for t in _mv), max(float(t.get('VPOS')) + float(t.get('HEIGHT')) for t in _mv)]
                        _nb = ET.Element(ns + 'TextBlock', ID=f'closing_block_tbl{k}', TYPE='text', HPOS=str(int(_bx[0])), VPOS=str(int(_bx[1])), WIDTH=str(int(_bx[2] - _bx[0])), HEIGHT=str(int(_bx[3] - _bx[1])))
                        b.addnext(_nb)
                        for tl in _mv: _nb.append(tl)
                        st['book_closing_out'] += 1; retyped[key] = tree
                        if len(_mv) == len(_own): b.set('TYPE', 'text'); st['book_closing_page'] += 1; continue   # the whole block is the closing: no table
                        if _ye is not None:   # 30 Nov: a new month's entries below the closing are a SECOND table: split them off, grid them on their own
                            _lo = [tl for tl in b.findall(ns + 'TextLine') if float(tl.get('VPOS')) + float(tl.get('HEIGHT')) / 2 >= _ye]
                            if len(_lo) >= T_MIN_LINES // 4:
                                _b2 = ET.Element(ns + 'TextBlock', ID=f'book_table2_{k}', TYPE='table', HPOS=str(x), VPOS=str(int(_ye)), WIDTH=str(w), HEIGHT=str(int(y + h - _ye)))
                                _nb.addnext(_b2)
                                for tl in _lo: _b2.append(tl)
                                blocks.append(_b2); st['book_closing_mid'] += 1
                        h = max(20, min(h, int(_yc - y) - 2))
            if GRID2 and BOOK_K and BOOK_GRID:   # 2 Dec: lines below grid2's foot that read as the month's closing leave the table as a closing block
                # (the grid ends at the closing; a word below the last row line would otherwise land in the last row)
                _G = GRID2.get(key) or []
                _G = [t for t in _G if not t.get('empty') and len(t.get('rows_cd', [])) >= 2]
                if _G:
                    _t = max(_G, key=lambda t: min(y + h, t['rows_cd'][-1][0]) - max(y, t['rows_cd'][0][0])); C_, D_ = _t['rows_cd'][-1]
                    _own = b.findall(ns + 'TextLine')
                    _mv = [tl for tl in _own if float(tl.get('VPOS')) + float(tl.get('HEIGHT')) / 2 > C_ + D_ * (float(tl.get('HPOS')) + float(tl.get('WIDTH')) / 2) + 10]
                    _txt = ' '.join(s_.get('CONTENT', '') for tl in _mv for s_ in tl.findall(ns + 'String'))
                    if _mv and len(_mv) < len(_own) and re.search(r'(?i)habiendo|biendo|firmo|escrituras|protocol|presente|contenidas|[ií]ndice', _txt):
                        _bx = [min(float(t.get('HPOS')) for t in _mv), min(float(t.get('VPOS')) for t in _mv), max(float(t.get('HPOS')) + float(t.get('WIDTH')) for t in _mv), max(float(t.get('VPOS')) + float(t.get('HEIGHT')) for t in _mv)]
                        _nb = ET.Element(ns + 'TextBlock', ID=f'closing_block_g2_{k}', TYPE='text', HPOS=str(int(_bx[0])), VPOS=str(int(_bx[1])), WIDTH=str(int(_bx[2] - _bx[0])), HEIGHT=str(int(_bx[3] - _bx[1])))
                        b.addnext(_nb)
                        for tl in _mv: _nb.append(tl)
                        st['grid2_closing_out'] += 1; retyped[key] = tree
            crop = im.crop((x, y, x + w, y + h))
            L = []
            own = b.findall(ns + 'TextLine')
            foreign = [tl for ob in root.iter(ns + 'TextBlock') if ob is not b and not (ob.get('ID') or '').startswith('closing_block') and (ob.get('TYPE') or '') not in ('table', 'table_cell', 'neighbour_page', 'stamp')
                       for tl in ob.findall(ns + 'TextLine') if x <= float(tl.get('HPOS')) + float(tl.get('WIDTH')) / 2 <= x + w and y <= float(tl.get('VPOS')) + float(tl.get('HEIGHT')) / 2 <= y + h] if TABLE_GRID == 'matrix' else []
            for tl in own + foreign:   # 23 Nov (Vicent): lines PP gave to another block but lying inside the table frame belong to the table
                lx, ly, lw, lh = (float(tl.get(a)) for a in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')); bl = (tl.get('BASELINE') or '').strip()
                base = ([[float(p.split(',')[0]) - x, float(p.split(',')[1]) - y] for p in bl.split()] if ',' in bl else
                        [[lx - x, (float(bl) if bl else ly + lh) - y], [lx + lw - x, (float(bl) if bl else ly + lh) - y]])
                ws = [dict(el=s_, line=tl, idx=ix_, box=[float(s_.get('HPOS')) - x, float(s_.get('VPOS')) - y, float(s_.get('HPOS')) + float(s_.get('WIDTH')) - x, float(s_.get('VPOS')) + float(s_.get('HEIGHT')) - y],
                           text=s_.get('CONTENT', ''), pero=s_.get('CONTENT', '')) for ix_, s_ in enumerate(tl.findall(ns + 'String')) if s_.get('HPOS') is not None]
                L.append(dict(el=tl, box=[lx - x, ly - y, lx + lw - x, ly + lh - y], baseline=base, words=ws, text=' '.join(q['text'] for q in ws)))
            if TABLE_GRID == 'matrix' and TIGHT:   # 23 Nov (Vicent: cells contain their text): word boxes shrunk to their ink (PERO boxes carry
                # line-height padding, so the boxes of two tight rows overlap although the print does not); written back to the Strings
                ink_ = _text_ink(crop, L)
                for l_ in L:
                    for q in l_['words']:
                        tb_ = _ink_box(ink_, q['box'])
                        if tb_ is not None and tb_ != q['box']: q['box'] = tb_; q['tight'] = True; st['words_tightened'] += 1
            if TABLE_GRID == 'matrix':
                dets = []
                try: qk = qwen_cols(crop, L) if os.environ.get('TABLE_QWEN_PRIOR', '1') == '1' else None   # 24 Nov: 0 = no column-count prior (GPU held by another model)
                except Exception as e: qk = None; st['qwen_col_errors'] += 1
                TM.BOOK = _bk   # 27 Nov (Vicent): Gipuzkoa forms are pre-printed per book -- the book's column count is the prior, its column grid the template
                if _bk:
                    if qk is None: qk = _bk['k']; st['book_k_prior'] += 1
                    if _bk['seps']: st['book_tpl'] += 1
                def _gc(crop):
                    if os.environ.get('TABLE_SAUVOLA') == '1' and os.environ.get('TABLE_IMAGES_ARE_SAUVOLA') != '1':   # 25 Nov (Vicent): rules and text ink from the Sauvola image (w51, k0.2): broken / faint rules come out solid
                        import numpy as _np
                        from PIL import Image as _I
                        sys.path.insert(0, os.path.join(os.path.dirname(HERE), 'gipu')); from sauvola import sauvola as _sv
                        return _I.fromarray(_sv(_np.asarray(crop.convert('L')))).convert('RGB')
                    return crop
                gcrop = _gc(crop)
                if BOOK_K and BOOK_GRID:   # 30 Nov (Vicent, cell-IoU test): Gipuzkoa pages -- the grid from the page's ruling (book_grid.py); BNE never sets TABLE_BOOK_K
                    import numpy as _np, book_grid as BG
                    _px = int(BOOK_GRID_PAD * w); _x0 = max(0, x - _px); _x1 = min(im.width, x + w + _px)
                    _ov = None
                    if GRID2:   # 1 Dec: the page's grid from gipu/grid2.py (page coordinates) -- the table whose rows overlap this block most
                        _G = GRID2.get(key)
                        if _G and _G[0].get('empty'):   # an empty form (the closing under the heads): the block is text, no table
                            b.set('TYPE', 'text'); retyped[key] = tree; st['grid2_empty'] += 1; print('TABLE_FALLBACK', key, b.get('ID'), 'grid2 empty form', flush=True); continue
                        if _G:
                            _ovl = lambda t: min(y + h, t['rows_cd'][-1][0]) - max(y, t['rows_cd'][0][0])
                            _t = max(_G, key=_ovl)
                            if _ovl(_t) > 0:
                                _ov = dict(cols=[(A_ + B_ * y - _x0, B_) for A_, B_ in _t['cols_ab']], rows=[(C_ + D_ * _x0 - y, D_) for C_, D_ in _t['rows_cd']]); st['grid2_used'] += 1
                    try: cells, info = BG.build(_np.asarray(_gc(im.crop((_x0, y, _x1, y + h))).convert('L')), x - _x0, L, w, h, dict(_bk or {}, vlm=VLMN.get(key) if nblk_ == 1 else None, name=key.split('__')[1] if key.count('__') >= 2 else None, override=_ov))
                    except Exception as e: st['fallback_book_grid_error'] += 1; print('TABLE_FALLBACK', key, b.get('ID'), 'book_grid', repr(e)[:200], flush=True); continue
                    st['book_grid'] += 1
                else:
                  try: cells, info = TM.build(gcrop, L, w, h, qwen_k=qk)
                  except Exception as e: st['fallback_matrix_error'] += 1; print('TABLE_FALLBACK', key, b.get('ID'), 'matrix', repr(e)[:200], flush=True); continue
                _sk = (info or {}).get('tpl_skipped') or [0, 0]
                if _bk and _bk['seps'] and BOOK_PAD > 0 and cells is not None and any(_sk):
                    # 28 Nov (Gipuzkoa): a column of the book's template fell outside the frame (the order-number column at the image edge, left out by the
                    # layout; an empty last column): the frame reaches out by that column's width and is fitted again, kept when it holds more columns
                    _s = _bk['seps']; _dl = min(x, int(BOOK_PAD * _s[0] * w)) if _sk[0] else 0
                    _dr = max(0, min(im.width - x - w, int(BOOK_PAD * (1 - _s[-1]) * w))) if _sk[1] and 1 - _s[-1] < 0.15 else 0
                    if _dl or _dr:
                        def _sh(bx_): return [bx_[0] + _dl, bx_[1], bx_[2] + _dl, bx_[3]]
                        L2 = [dict(l_, box=_sh(l_['box']), baseline=[[p_[0] + _dl, p_[1]] for p_ in l_['baseline']], words=[dict(q, box=_sh(q['box'])) for q in l_['words']]) for l_ in L]
                        crop2 = im.crop((x - _dl, y, x + w + _dr, y + h))
                        try: c2, i2 = TM.build(_gc(crop2), L2, w + _dl + _dr, h, qwen_k=qk)
                        except Exception: c2, i2 = None, {}
                        if c2 is not None and i2.get('cols', 0) > info.get('cols', 0):
                            cells, info, L, crop = c2, i2, L2, crop2; x -= _dl; w += _dl + _dr; st['book_frame_padded'] += 1
                if os.environ.get('TABLE_DEBUG') == '1': print('TABLE_DEBUG_OK', key, b.get('ID'), json.dumps({k_: v_ for k_, v_ in (info or {}).items() if k_ in ('rule_x', 'tpl_fit', 'tpl_added', 'tpl_dropped', 'tpl_skipped', 'xcov_lohi', 'cols', 'col_source', 'group_mode', 'entries', 'rows', 'rows_on_rules', 'rule_splits', 'lattice', 'slant_deg', 'drawn', 'hp_top', 'ys_b', 'H_', 'tpl_scale', 'top', 'row_y', 'entry_anchor', 'rule_starts', 'title_rows', 'f0', 'chain', 'f1', 'heads0', 'mh', 'pd_y', 'ink_tokens', 'strips_dropped', 'vlm_n', 'grid_n', 'vlm_added', 'vlm_removed', 'starts_y', 'bounds_y', 'foot', 'body_y', 'hr', 'head_fixed', 'pen_cc')}, default=str), 'crop_x', x, 'w', w, flush=True)
                st['matrix_tables'] += 1; st['dewarped'] += bool(info.get('dewarped')); st['panels'] += bool(info.get('panels')); st['qwen_disagree'] += (info.get('qwen_agrees') is False)
            else:
                try: dets = tatr(crop, key)
                except Exception as e: st['fallback_tatr_error'] += 1; print('TABLE_FALLBACK', key, b.get('ID'), repr(e)[:200], flush=True); continue
                cells, info = TG.build(dict(lines=L), dets, w, h)
            if cells is None or info.get('cols', 0) < 2:
                st['fallback_lt2_cols'] += 1; print('TABLE_FALLBACK', key, b.get('ID'), 'cols<2', flush=True)
                if os.environ.get('TABLE_DEBUG') == '1': print('TABLE_DEBUG', key, json.dumps({k_: v_ for k_, v_ in (info or {}).items() if not isinstance(v_, (list, dict)) or k_ in ('rule_x', 'valleys', 'merge_log', 'xcov_lohi')}, default=str)[:1500], flush=True)
                continue
            hb = [d['box'] for d in dets if d['label'] == 'table column header' and d['score'] >= 0.5]
            ncols = info['cols']; byrow = collections.defaultdict(list)
            for c in cells: byrow[c['row_nums'][0]].append(c)
            hrows = ({r_ for r_ in byrow if r_ < (info.get('header_rows') or 0)} if TABLE_GRID == 'matrix' else
                     {r_ for r_, cs in byrow.items() if hb and any(hb_[1] - 2 <= (cs[0]['bbox'][1] + cs[0]['bbox'][3]) / 2 <= hb_[3] + 2 for hb_ in hb)})
            if TABLE_TEXT == 'line':   # every String of the block must land in exactly one cell, else the block stays as lines
                nstr = len(b.findall(f'{ns}TextLine/{ns}String')) + sum(len(tl.findall(ns + 'String')) for tl in foreign); ids_ = [id(q['el']) for c in cells for q in c['words']]
                if len(ids_) != nstr or len(set(ids_)) != nstr: st['fallback_word_loss'] += 1; print('TABLE_FALLBACK', key, b.get('ID'), f'words {len(set(ids_))}/{nstr}', flush=True); continue
            body = [r_ for r_ in byrow if r_ not in hrows]
            if not body: st['fallback_no_body'] += 1; continue
            orph = [r_ for r_ in body if sum(1 for c in byrow[r_] if c['words']) == 1]
            if TM.BOOK and not (b.get('ID') or '').startswith('book_table_') and (info.get('free_rows') or 0) / max(1, info.get('body_rows') or 1) >= BOOK_GATE_FREE:
                # 28 Nov (Gipuzkoa): in a tabular book, a page written across the printed columns (a certification) is plain text, not one big cell
                b.set('TYPE', 'text'); retyped[key] = tree; st['book_free_text'] += 1; print('TABLE_FALLBACK', key, b.get('ID'), 'book free text', flush=True); continue
            if (b.get('ID') or '').startswith('book_table_'):   # 27-28 Nov (Gipuzkoa): a page promoted to a table by its book (book_template.py) keeps plain
                # lines unless the grid looks like a table: most filled body rows hold text in >= 2 cells, free text (lines written across the columns:
                # a certification) does not fill the body, and -- without entry rows anchored on the order numbers -- a row does not swallow many lines
                filled_ = [r_ for r_ in body if any(c['words'] for c in byrow[r_])]
                multi_ = sum(1 for r_ in filled_ if sum(1 for c in byrow[r_] if c['words']) >= 2)
                nl_ = len({id(q['line']) for r_ in filled_ for c in byrow[r_] for q in c['words']})
                free_ = (info.get('free_rows') or 0) / max(1, info.get('body_rows') or 1)
                if info.get('grid') == 'book_grid' and info.get('heads'): pass   # 30 Nov: the page's printed column heads say it is the table (a continuation row fills one cell)
                elif (not filled_ or multi_ / len(filled_) < BOOK_GATE_MULTI or free_ >= BOOK_GATE_FREE
                        or (info.get('group_mode') != 'entry numbers' and not info.get('entry_anchor') and nl_ / len(filled_) > BOOK_GATE_LPR)):   # 30 Nov: book_grid entries (numbers / drawn rules / place column) hold many lines by design
                    st['fallback_book_gate'] += 1; print('TABLE_FALLBACK', key, b.get('ID'), f'book gate multi={multi_}/{len(filled_)} free={free_:.2f} lines/row={nl_ / max(1, len(filled_)):.1f}', flush=True); continue
            st['body_rows'] += len(body); st['orphan_body_rows'] += len(orph)
            ti = len(tables); tables.append(dict(key=key, tree=tree, ns=ns, block=b, k=k, nblocks=len(blocks), x=x, y=y, cells=cells, info=info, orphans=orph, lines=L, foreign=foreign))
            for i, c in enumerate(cells):
                if not c['words'] or TABLE_TEXT == 'line': continue
                wsr = sorted(c['words'], key=lambda q: ((float(q['line'].get('VPOS')) if q.get('line') is not None else q['box'][1]), q['box'][0])); pero = ' '.join(q['pero'] for q in wsr)
                bx0 = min(c['bbox'][0], min(q['box'][0] for q in wsr)); bx1 = max(c['bbox'][2], max(q['box'][2] for q in wsr))
                cc = crop.crop((int(max(0, bx0)), int(max(0, c['bbox'][1])), int(min(w, bx1)), int(min(h, c['bbox'][3])))); cw, ch = cc.size
                jobs.append(((ti, i, pero), [{'role': 'user', 'content': [{'type': 'image_pil', 'image_pil': cc}, {'type': 'text', 'text': INSTR.format(pero=pero.replace('"', "'"))}]}],
                             SamplingParams(temperature=0.0, max_tokens=min(512, 48 + 4 * math.ceil(cw / max(1, ch)) + 6 * len(pero.split())), logprobs=0,
                                            structured_outputs=StructuredOutputsParams(regex=CELL_RE))))
st['cells_read'] = len(jobs); t1 = time.time(); remap = {}
outs = llm.chat([j[1] for j in jobs], [j[2] for j in jobs]) if jobs else []
st['read_wall_s'] = round(time.time() - t1, 1); res = {}
for (key3, _m, _s), o in zip(jobs, outs):
    st['prompt_tokens'] += len(o.prompt_token_ids or []); st['gen_tokens'] += len(o.outputs[0].token_ids or [])
    try: res[key3[:2]] = parse(o.outputs[0]) + (key3[2],)
    except Exception: st['cell_read_failed'] += 1
fails_by_t = collections.Counter(k_[0] for (k_, _m, _s) in jobs if k_[:2] not in res); tot_by_t = collections.Counter(k_[0] for (k_, _m, _s) in jobs)
touched = set()
for ti, T in enumerate(tables):
    if tot_by_t[ti] and fails_by_t[ti] / tot_by_t[ti] > CELL_FAIL_MAX: st['fallback_cell_fail'] += 1; print('TABLE_FALLBACK', T['key'], T['block'].get('ID'), 'cell reads failed', flush=True); continue
    ns = T['ns']; b = T['block']; parent = b.getparent(); pos = parent.index(b); pre = f"t{T['k']}_" if T['nblocks'] > 1 else ''
    root = T['tree'].getroot(); tags = root.find(ns + 'Tags')
    have = {e.get('ID') for e in tags} if tags is not None else set()
    new = []; X, Y = T['x'], T['y']; used_ids = set()
    for i, c in enumerate(T['cells']):
        r_, c_ = c['row_nums'][0], c['column_nums'][0]; poly = [(px + X, py + Y) for px, py in c['polygon']]
        bx = [min(p[0] for p in poly), min(p[1] for p in poly), max(p[0] for p in poly), max(p[1] for p in poly)]
        cid = f'{pre}tcell_r{r_}_c{c_}'; nd_ = 1
        while cid in used_ids: nd_ += 1; cid = f'{pre}tcell_r{r_}_c{c_}_d{nd_}'   # unique IDs (xs:ID) even if two cells share a top-left (r, c)
        used_ids.add(cid); st['dup_cell_ids'] += nd_ > 1
        cb = ET.Element(ns + 'TextBlock', ID=cid, TYPE='table_cell', HPOS=str(int(bx[0])), VPOS=str(int(bx[1])), WIDTH=str(int(bx[2] - bx[0])), HEIGHT=str(int(bx[3] - bx[1])))
        refs = [t_ for t_ in (b.get('TAGREFS') or '').split() if t_.startswith('LT_')]
        if len(c['row_nums']) > 1 or len(c['column_nums']) > 1:
            sid = f"TBL_span_r{len(c['row_nums'])}_c{len(c['column_nums'])}"; refs.append(sid)
            if tags is not None and sid not in have: ET.SubElement(tags, ns + 'OtherTag', ID=sid, TYPE='table', LABEL=f"rowspan={len(c['row_nums'])} colspan={len(c['column_nums'])}"); have.add(sid)
        if refs: cb.set('TAGREFS', ' '.join(refs))
        sh = ET.SubElement(cb, ns + 'Shape'); ET.SubElement(sh, ns + 'Polygon', POINTS=' '.join(f'{int(px)},{int(py)}' for px, py in poly))
        if c['words']:
            wsr = sorted(c['words'], key=lambda q: ((float(q['line'].get('VPOS')) if q.get('line') is not None else q['box'][1]), q['box'][0])); got = res.get((ti, i))
            # 23 Nov (Vicent): the cell's TEXT line keeps the true text geometry -- the union of its words' boxes (contour) and their bottom
            # (baseline); the cell polygon stays on the TextBlock
            ux0 = int(min(q['box'][0] for q in wsr) + X); uy0 = int(min(q['box'][1] for q in wsr) + Y); ux1 = int(max(q['box'][2] for q in wsr) + X); uy1 = int(max(q['box'][3] for q in wsr) + Y)
            if TABLE_PER_LINE and TABLE_TEXT == 'line':
                _per_line_cell(cb, cid, wsr, T, ns, remap, recs, st)
                new.append(cb); continue
            tl = ET.SubElement(cb, ns + 'TextLine', ID=cid.replace('tcell_', 'tline_', 1), HPOS=str(ux0), VPOS=str(uy0), WIDTH=str(max(1, ux1 - ux0)), HEIGHT=str(max(1, uy1 - uy0)), BASELINE=str(uy1))
            sh2 = ET.SubElement(tl, ns + 'Shape'); ET.SubElement(sh2, ns + 'Polygon', POINTS=f'{ux0},{uy0} {ux1},{uy0} {ux1},{uy1} {ux0},{uy1}')
            if not (bx[0] - 1 <= ux0 and bx[1] - 1 <= uy0 and ux1 <= bx[2] + 1 and uy1 <= bx[3] + 1): st['cells_text_protruding'] += 1   # the cell must contain its text
            if TABLE_TEXT == 'line':   # method A: the line read's own Strings, moved
                for n_, q in enumerate(wsr):
                    if q.get('tight'):   # the String's box = its ink (see TIGHT)
                        o_ = [float(q['el'].get(k_)) for k_ in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')]   # never outside the String's original box
                        nx0 = max(o_[0], round(q['box'][0] + X)); ny0 = max(o_[1], round(q['box'][1] + Y)); nx1 = min(o_[0] + o_[2], round(q['box'][2] + X)); ny1 = min(o_[1] + o_[3], round(q['box'][3] + Y))
                        if nx1 > nx0 and ny1 > ny0:
                            q['el'].set('HPOS', str(int(nx0))); q['el'].set('VPOS', str(int(ny0))); q['el'].set('WIDTH', str(int(nx1 - nx0))); q['el'].set('HEIGHT', str(int(ny1 - ny0)))
                    tl.append(q['el']); remap[(T['key'], q['line'].get('ID'), q['idx'])] = (tl.get('ID'), n_)
                    if q['line'].get('PROCESSINGREFS') == 'proc_pero': tl.set('PROCESSINGREFS', 'proc_pero')
                st['hyp_dropped'] += sum(1 for l_ in {id(q['line']): q['line'] for q in wsr}.values() for e_ in l_ if qn(e_) == 'HYP')
                st['cells_with_text'] += 1; st['cells_proc_pero'] += tl.get('PROCESSINGREFS') == 'proc_pero'
                recs.append(dict(page=T['key'], cell=cid, text=' '.join(q['text'] for q in wsr), source_lines=sorted({q['line'].get('ID') for q in wsr})))
            elif got:
                text, ditto, qw = got[0], got[1], got[2]; pero = got[3]
                ux0 = min(q['box'][0] for q in wsr) + X; ux1 = max(q['box'][2] for q in wsr) + X; uy0 = min(q['box'][1] for q in wsr) + Y; uy1 = max(q['box'][3] for q in wsr) + Y
                same = len(qw) == len(wsr); step = (ux1 - ux0) / max(1, len(qw))
                for n_, (wt, wc) in enumerate(qw):
                    bb = ([wsr[n_]['box'][0] + X, wsr[n_]['box'][1] + Y, wsr[n_]['box'][2] + X, wsr[n_]['box'][3] + Y] if same else [ux0 + n_ * step, uy0, ux0 + (n_ + 1) * step, uy1])
                    s_ = ET.SubElement(tl, ns + 'String', CONTENT=wt, HPOS=str(int(bb[0])), VPOS=str(int(bb[1])), WIDTH=str(max(1, int(bb[2] - bb[0]))), HEIGHT=str(max(1, int(bb[3] - bb[1]))), WC=f'{wc:.4f}')
                    if same and wsr[n_]['pero'] != wt: a_ = ET.SubElement(s_, ns + 'ALTERNATIVE', PURPOSE='pero'); a_.text = wsr[n_]['pero']
                if not same and pero != text and len(tl):
                    a_ = ET.Element(ns + 'ALTERNATIVE', PURPOSE='pero'); a_.text = pero; tl.findall(ns + 'String')[0].insert(0, a_)
                recs.append(dict(page=T['key'], cell=cid, pero=pero, text=text, ditto=ditto, words_same_count=same))
            else:   # read failed for this cell (within CELL_FAIL_MAX): keep PERO's words
                for q in wsr: tl.append(q['el'])
                recs.append(dict(page=T['key'], cell=cid, pero=' '.join(q['pero'] for q in wsr), text=None))
        new.append(cb)
    parent.remove(b)
    for tl in T.get('foreign') or []:   # the foreign lines' Strings now live in cells: drop the emptied lines (and blocks left without lines)
        ob = tl.getparent()
        if ob is not None and not tl.findall(ns + 'String'):
            ob.remove(tl); st['foreign_lines_moved'] += 1
            if not ob.findall(ns + 'TextLine') and ob.getparent() is not None: ob.getparent().remove(ob); st['foreign_blocks_emptied'] += 1
    for n_, cb in enumerate(new): parent.insert(pos + n_, cb)
    st['tables_converted'] += 1; st['cells_written'] += len(new); touched.add(T['key'])
    if os.environ.get('TABLE_INFO_OUT'):   # DRY only: the fit's info per table (header rows, dewarp, ...) for renders
        with open(os.environ['TABLE_INFO_OUT'], 'a') as fo_: fo_.write(json.dumps(dict(page=T['key'], block=b.get('ID'), prefix=pre, x=X, y=Y, info={k_: v_ for k_, v_ in T['info'].items() if isinstance(v_, (int, float, str, bool, list, type(None)))}), default=str) + '\n')
    st['header_spans'] += T['info'].get('header_spans', 0); st['words_crossing_separator'] += T['info'].get('words_crossing_separator', 0); st['words'] += T['info'].get('words', 0)
    if len(T['orphans']) and st['orphan_examples'] < 10:
        print('ORPHAN_ROWS', T['key'], T['block'].get('ID'), len(T['orphans']), 'of', T['info']['rows'], flush=True); st['orphan_examples'] += 1
done_ = set()
for ti, T in enumerate(tables):   # all-or-nothing: temp files first, then rename (a crash leaves the shard as the line read wrote it)
    if T['key'] in touched and T['key'] not in done_: T['tree'].write(files[T['key']] + '.tbltmp', encoding='utf-8', xml_declaration=True); done_.add(T['key'])
for k_ in sorted(set(retyped) - done_): retyped[k_].write(files[k_] + '.tbltmp', encoding='utf-8', xml_declaration=True); done_.add(k_)   # 28 Nov: book free-text pages (TYPE text)
for k_ in done_: os.replace(files[k_] + '.tbltmp', files[k_])
if TABLE_TEXT == 'line' and touched:
    with open(f'{A.od}/table_line_map.jsonl', 'w') as fo:
        for (k_, ol, oi), (nl, ni) in remap.items(): fo.write(json.dumps(dict(page_key=k_, orig_line_id=ol, orig_word_idx=oi, line_id=nl, word_idx=ni)) + '\n')
    ae = f'{A.od}/abbr_expansions.jsonl'
    if os.path.exists(ae):   # expansions follow their String into the cell line
        rows_ = [json.loads(l) for l in open(ae) if l.strip()]
        for r in rows_:
            m_ = remap.get((r['page_key'], r['line_id'], r['word_idx']))
            if m_: r.update(orig_line_id=r['line_id'], orig_word_idx=r['word_idx'], line_id=m_[0], word_idx=m_[1]); st['abbr_remapped'] += 1
        with open(ae + '.tmp', 'w') as fo:
            for r in rows_: fo.write(json.dumps(r, ensure_ascii=False) + '\n')
        os.replace(ae + '.tmp', ae)
st['table_text'] = TABLE_TEXT; st['grid_params'] = {k_: TG.PARAMS[k_] for k_ in ('PRUNE', 'QFIT', 'CONT_MERGE', 'BODY_SPANS')}
st['cont_merged'] = sum(T_['info'].get('cont_merged', 0) for T_ in tables); st['cols_total'] = sum(T_['info'].get('cols', 0) for T_ in tables)
with open(f'{A.od}/table_cells.jsonl', 'w') as fo:
    for r in recs: fo.write(json.dumps(r, ensure_ascii=False) + '\n')
try:   # 23 Nov (Vicent): words outside their cell, counted on the written pages (report; interlocking rows are expected)
    import table_checks as _TC; st['words_outside_cell'] = _TC.words_outside(A.od, {T_['key'] for T_ in tables})
except Exception as e_: st['words_outside_cell'] = dict(error=repr(e_)[:200])
st['wall_s'] = round(time.time() - t0, 1); json.dump(dict(st), open(f'{A.od}/table_stats.json', 'w'), indent=1); print('TABLES', json.dumps(dict(st)), flush=True)
