# source: archAIc printed-docs pipeline, runners/bne/qwen_lines.py, copied verbatim
# edited: private default paths replaced by env
"""BNE production: Qwen3-VL-8B supplies the TEXT of every line (venv: qwen_vllm). PERO = line detection, polygons, order; PP-DocLayout = labels.
Usage: qwen_lines.py <shard_out_dir> (--parquet <file> --theme <theme> | --images <dir>)
Per TextLine of every ALTO v4.4 in the dir:
  crop  = PERO's real line polygon (Shape/Polygon), bbox + PAD 1, polygon mask, no dilation, outside filled with the crop's p90 colour, native pixels
  read  = Qwen/Qwen3-VL-8B-Instruct, prompt "transcribe only the one text line in this image; output exactly one line", greedy,
          max_tokens = min(512, 32 + 4*ceil(w/h)), sampled-token logprobs; all lines of the shard in one vLLM batch
  guards= repeat stop (post-check: cut at the 41st repeat of one char); newline -> keep the segment closest (CER) to PERO's line text;
          over-long (chars per px > 2.5 x page median of PERO's chars per px and > 1.8 x PERO length + 10) -> flagged, text kept; all counted
  look-alikes: Cyrillic/Greek letters with a Latin twin folded to Latin in words in Latin context (homofold; counted homoglyph_folded_words); casing taken from PERO's word when PERO read the same letters in another case (homoglyph_case_from_pero)
  'б' next to digits or '.' -> '6' (be_to_6). PERO fallback: a line whose Qwen text keeps genuine non-Latin letters (no Latin twin) while PERO's
  line has none keeps PERO's Strings, Qwen's words as <ALTERNATIVE PURPOSE="qwen WC=.."> (pero_fallback_lines, qwen_alternatives)
  loop fallback (loop_guard.py): token > 60 chars, a 1-20 char substring repeated >= 5 times, length > 2 x PERO + 20, or the token cap hit ->
  PERO's Strings, Qwen's words (cut to 60 chars) as qwen ALTERNATIVEs (loop_fallback); writer guard: CONTENT/ALTERNATIVE <= 200 bytes (bytes_capped)
  bleed fallback: a bleed line (neighbour's PERO text inside Qwen's, not in its own PERO) that is also longer than PERO's (more words) keeps PERO's
  Strings with Qwen's words as qwen ALTERNATIVEs (bleed_fallback)
  empty Qwen output -> the line keeps PERO's Strings unchanged (counted; sidecar source="pero")
ALTO rewrite of the line (Shape kept): one <String> per Qwen word, CONTENT = Qwen word, WC = min over the word's tokens of exp(logprob);
  PERO words aligned to Qwen words (difflib on case/accent-folded words); geometry = PERO's word box where 1:1, otherwise the PERO span of the
  differing block split proportionally to character counts; where PERO's word differs it is kept inside the String as
  <ALTERNATIVE PURPOSE="pero WC=<PERO word WC>">PERO word</ALTERNATIVE>; <SP/> between Strings.
Sidecar <dir>/pero_lines.jsonl {line_id, page_key, text (PERO raw line text), qwen_text, source, guard}; stats <dir>/qwen_lines_stats.json (incl. bleed)."""
import sys, os, io, json, time, math, re, glob, difflib, unicodedata, argparse
HERE = os.path.dirname(os.path.abspath(__file__)); sys.path.insert(0, os.path.dirname(HERE))
sys.path.insert(0, os.path.join(HERE, '..', '..', 'models', 'bne')); from img_safe import open_rgb   # 21 Nov: tolerant image decode (IMAGE_TRUNCATED_OK)
from common import GpuPeak, ROOT
import numpy as np
from lxml import etree as ET
from PIL import Image, ImageDraw
import vllm
from vllm import LLM, SamplingParams
from vllm.sampling_params import StructuredOutputsParams
sys.path.insert(0, HERE)
from loop_guard import loop_reasons, trunc_word, cap_bytes, cap_trim, LEAD_TAIL
from watermark import classify as wm_classify
Image.MAX_IMAGE_PIXELS = None
ap = argparse.ArgumentParser(); ap.add_argument('od'); ap.add_argument('--parquet'); ap.add_argument('--theme'); ap.add_argument('--images'); ap.add_argument('--pero-raw-dir'); A = ap.parse_args()
MODEL = 'Qwen/Qwen3-VL-8B-Instruct'; GU = float(os.environ.get('GPU_UTIL', '0.30')); PAD = 1
PROMPT = 'transcribe only the one text line in this image; output exactly one line'
# LINE_PROMPT selects the line prompt (A/B cells of ab_prompt.py): current | json_pure | json_count | json_hint. JSON cells: system PALEO,
# vLLM structured output {"words":[{"text":str}]} via WORDS_RE (bounded whitespace) + the format stated in the prompt, max_tokens = min(1024, 48 + 4*ceil(w/h) + 8*N_pero)
LINE_PROMPT = os.environ.get('LINE_PROMPT', 'current')
_W = r'[ \n]{0,6}'   # bounded whitespace between JSON tokens (schema mode lets Qwen loop on whitespace until the cap)
_S = r'"([^"\\\n]|\\["\\/bfnrt])*"'
WORDS_RE = r'\{' + _W + r'"words"' + _W + ':' + _W + r'\[' + _W + r'(\{' + _W + r'"text"' + _W + ':' + _W + _S + _W + r'\}(' + _W + ',' + _W + r'\{' + _W + r'"text"' + _W + ':' + _W + _S + _W + r'\}){0,199})?' + _W + r'\]' + _W + r'\}'
HYPS_RE = r'\{' + _W + r'"hypotheses"' + _W + ':' + _W + r'\[' + _W + _S + (r'(' + _W + ',' + _W + _S + r'){4}') + _W + r'\]' + _W + r'\}'
FMT = ' Answer only with JSON of the form {"words":[{"text":"..."}]}.'   # without it Qwen3-VL-8B, forced into JSON, emits whitespace then an empty list
PALEO = ('You are an expert palaeographer. Transcribe exactly what is written, in whatever language it is. '
         'Preserve original spelling; do not modernise or translate.')
PURE = 'Transcribe the line in the image, one entry per written word, left to right.'
WSCHEMA = {'type': 'object', 'properties': {'words': {'type': 'array', 'items': {'type': 'object', 'properties': {'text': {'type': 'string'}},
           'required': ['text'], 'additionalProperties': False}}}, 'required': ['words'], 'additionalProperties': False}
REP = re.compile(r'(.)\1{40,}')
DASH = str.maketrans({c: '\u2014' for c in '\u4e00\u30fc\u2500\u2015\u2501\uff0d'})   # dash look-alikes -> EM DASH (1:1, keeps char offsets)


# Cyrillic/Greek look-alikes -> Latin (1:1, keeps char offsets). Printed small caps included (м т н к). ° ª º are untouched.
HOMO = dict(zip('АВЕКМНОРСТХУЅІЈаеорсухіјѕԁмтнкΑΒΕΖΗΙΚΜΝΟΡΤΥΧοιρνκ', 'ABEKMHOPCTXYSIJaeopcyxijsdmthkABEZHIKMNOPTYXoipvk'))
BE6 = re.compile(r'(?<=[0-9.])\u0431|\u0431(?=[0-9.])')
islatin = lambda ch: unicodedata.category(ch).startswith('L') and 'LATIN' in unicodedata.name(ch, '')


def homofold(txt, pero):
    """fold a word when every non-Latin letter in it has a Latin twin and it stands in Latin context (Latin letters in the word, elsewhere in the
    line, or in PERO's reading of the line); genuine Cyrillic/Greek words (no Latin context, or letters without a twin) are left alone"""
    words = re.split(r'(\s+)', txt); n = nc = 0; pw = (pero or '').split()
    for i, w in enumerate(words):
        nl = nonlatin(w)
        if not nl or not all(c in HOMO for c in nl): continue
        ctx = any(islatin(c) for c in w) or any(islatin(c) for j, x in enumerate(words) if j != i for c in x) or any(islatin(c) for c in pero or '')
        if not ctx: continue
        f_ = ''.join(HOMO.get(c, c) for c in w); n += 1   # per letter, case kept (Т->T, о->o)
        same = [p for p in pw if p != f_ and p.lower() == f_.lower()]   # PERO read the same letters in another case (TOMO vs Tomo) -> PERO's casing
        if same: f_ = same[0]; nc += 1
        words[i] = f_
    return ''.join(words), n, nc


def jwords(raw, salvage=False):
    """[(start, end, word)] for {"words":[{"text":"..."}]}: whitespace-split pieces of each value string, spans in raw chars.
    None if raw is not valid JSON (unless salvage: then whatever complete or partial value strings exist)."""
    if not salvage:
        try: json.loads(raw)
        except Exception: return None
    out = []; in_s = esc = False; depth = 0; colon = False; start = None; buf = []; bpos = []
    for i, ch in enumerate(raw):
        if in_s:
            if esc:
                esc = False; buf.append({'n': '\n', 't': '\t', '"': '"', '\\': '\\', '/': '/'}.get(ch, ch)); bpos.append(i); continue
            if ch == '\\': esc = True; continue
            if ch == '"':
                in_s = False
                if start is not None:
                    w = ''.join(buf)
                    for mm in re.finditer(r'\S+', w): out.append((bpos[mm.start()], bpos[mm.end() - 1] + 1, mm.group(0)))
                start = None
            else: buf.append(ch); bpos.append(i)
            continue
        if ch == '[': depth += 1; colon = False
        elif ch == ']': depth = max(0, depth - 1)
        elif ch in '{,': colon = False
        elif ch == ':': colon = True
        elif ch == '"': in_s = True; buf = []; bpos = []; start = i + 1 if (depth > 0 and colon) else None; colon = False
    if in_s and start is not None and salvage:
        w = ''.join(buf)
        for mm in re.finditer(r'\S+', w): out.append((bpos[mm.start()], bpos[mm.end() - 1] + 1, mm.group(0)))
    return out


def nonlatin(t):
    """letters outside Latin script (CJK, Cyrillic, Greek, ...); punctuation/symbols/digits/marks are ignored"""
    out = []
    for ch in t:
        if ch not in 'ºª' and unicodedata.category(ch).startswith('L') and 'LATIN' not in unicodedata.name(ch, ''): out.append(ch)
    return out
fold = lambda s: re.sub(r'\s+', ' ', ''.join(c for c in unicodedata.normalize('NFKD', s or '') if not unicodedata.combining(c)).lower()).strip()
qn = lambda e: e.tag.split('}')[-1]


def cer(a, b):
    a, b = fold(a), fold(b); return difflib.SequenceMatcher(a=a, b=b, autojunk=False).ratio()


def crop(im, poly):
    W, H = im.size; a = np.asarray(poly, float); x0, y0, x1, y1 = a[:, 0].min(), a[:, 1].min(), a[:, 0].max(), a[:, 1].max()
    cx0, cy0 = max(0, int(math.floor(x0)) - PAD), max(0, int(math.floor(y0)) - PAD)
    c = im.crop((cx0, cy0, min(W, int(math.ceil(x1)) + PAD + 1), min(H, int(math.ceil(y1)) + PAD + 1)))
    if c.size[0] < 4 or c.size[1] < 4: return c.resize((max(4, c.size[0]), max(4, c.size[1])))
    m = Image.new('L', c.size, 0); ImageDraw.Draw(m).polygon([(px - cx0, py - cy0) for px, py in a.tolist()], fill=255)
    bgc = tuple(int(v) for v in np.percentile(np.asarray(c).reshape(-1, 3), 90, axis=0))
    return Image.composite(c, Image.new('RGB', c.size, bgc), m)


TALL = float(os.environ.get('TALL_LINE', '2.0'))   # a line taller than TALL x the page's median line height is cropped as a widened box (0 = off)
TALL_WIDEN = float(os.environ.get('TALL_WIDEN', '1.0'))   # widen a tall line's box by this x its height on each side
CROP = os.environ.get('CROP', 'polygon')   # polygon (PERO polygon) | band (baseline band, crop d: for v2-rebuilt shards whose polygon is the rectangle)


def band_crops(im, lines):
    """crop d: per line the band baseline-up .. baseline+down (v2: baseline = one y over the line's x range, up/down from the line box);
    a pixel claimed by several bands goes to the nearest baseline, so no pixel belongs to two lines; outside the band = the crop's p90 colour"""
    W, H = im.size; best = np.full((H, W), np.inf, np.float32); owner = np.full((H, W), -1, np.int32); ids = []
    for i, l in enumerate(lines):
        ids.append(l['id']); x, y, w, h = l['box']
        try: yb = float(str(l['bl']).split()[0].split(',')[-1])
        except Exception: yb = y + 0.75 * h
        up, dn = max(1.0, yb - y), max(1.0, y + h - yb)
        x0, x1 = max(0, x), min(W - 1, x + w)
        y0, y1 = max(0, int(math.floor(yb - up))), min(H - 1, int(math.ceil(yb + dn)))
        if x1 <= x0 or y1 <= y0: continue
        d_ = np.arange(y0, y1 + 1, dtype=np.float32)[:, None] - yb; dist = np.repeat(np.abs(d_), x1 - x0 + 1, axis=1)
        sl = (slice(y0, y1 + 1), slice(x0, x1 + 1)); upd = dist < best[sl]; best[sl][upd] = dist[upd]; owner[sl][upd] = i
    out = {}
    for i, lid in enumerate(ids):
        ys, xs = np.nonzero(owner == i)
        if len(xs) == 0: continue
        cx0, cy0, cx1, cy1 = xs.min(), ys.min(), xs.max() + 1, ys.max() + 1
        c = im.crop((cx0, cy0, cx1, cy1)); m = Image.fromarray(((owner[cy0:cy1, cx0:cx1] == i) * 255).astype(np.uint8))
        bgc = tuple(int(v) for v in np.percentile(np.asarray(c).reshape(-1, 3), 90, axis=0))
        out[lid] = Image.composite(c, Image.new('RGB', c.size, bgc), m)
    return out


# ---- collect lines
pages = {}
for apath in sorted(glob.glob(f'{A.od}/*.alto.xml')):
    key = os.path.basename(apath)[:-len('.alto.xml')]; tree = ET.parse(apath); root = tree.getroot()
    ns = root.tag[1:].split('}')[0]; L = []
    for tl in root.iter(f'{{{ns}}}TextLine'):
        if (tl.getparent().get('TYPE') or '') == 'table_cell': continue   # 21 Nov: table cells are read per cell by table_pass.py (TABLES=1)
        pe = tl.find(f'{{{ns}}}Shape/{{{ns}}}Polygon')
        poly = [tuple(map(float, p.split(','))) for p in pe.get('POINTS').split()] if pe is not None else None
        words = [dict(text=s.get('CONTENT', ''), x=int(float(s.get('HPOS'))), y=int(float(s.get('VPOS'))), w=int(float(s.get('WIDTH'))), h=int(float(s.get('HEIGHT'))),
                      wc=s.get('WC')) for s in tl if qn(s) == 'String']
        L.append(dict(el=tl, id=tl.get('ID'), poly=poly, words=words, pero=' '.join(w['text'] for w in words), bl=tl.get('BASELINE'),
                      box=[int(float(tl.get(k))) for k in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')]))
    for n_, l_ in enumerate(L): l_['prev'] = L[n_ - 1]['pero'] if n_ else ''
    hs = [l['box'][3] for l in L if l['box'][3] > 0]
    cpp = [len(l['pero']) / max(1, l['box'][2]) for l in L if l['pero']]
    pages[key] = dict(path=apath, tree=tree, ns=ns, lines=L, cpp_median=float(np.median(cpp)) if cpp else 0.0, h_median=float(np.median(hs)) if hs else 0.0)


def images():
    if A.images:
        for key in pages:
            fs = glob.glob(f'{A.images}/{key}.*')
            if fs: yield key, Image.open(fs[0]).convert('RGB')
        return
    import pyarrow.parquet as pq
    f = pq.ParquetFile(A.parquet)
    for rg in range(f.metadata.num_row_groups):
        for r in f.read_row_group(rg, columns=['image', 'issue_uuid', 'page']).to_pylist():
            key = f"{A.theme}__{r['issue_uuid']}__p{int(r['page']):04d}"
            if key in pages: yield key, open_rgb(r['image']['bytes'], key)[0]   # 21 Nov: tolerant decode


jobs = []; N_TALL = [0]
for key, im in images():
    bands = band_crops(im, pages[key]['lines']) if CROP == 'band' else {}
    for l in pages[key]['lines']:
        if not l['poly'] or len(l['poly']) < 3: continue
        tall = TALL and pages[key]['h_median'] and l['box'][3] > TALL * pages[key]['h_median']
        if tall:   # display lines (mastheads): PERO's polygon often clips the first/last glyph; crop the box widened by half its height, unmasked
            x, y, w, h = l['box']; m = int(TALL_WIDEN * h)
            c = im.crop((max(0, x - m), max(0, y - PAD), min(im.size[0], x + w + m), min(im.size[1], y + h + PAD + 1))); N_TALL[0] += 1
        elif CROP == 'band':
            if l['id'] not in bands: continue
            c = bands[l['id']]
        else: c = crop(im, l['poly'])
        w, h = c.size
        if LINE_PROMPT == 'current':
            jobs.append((key, l, [{'role': 'user', 'content': [{'type': 'image_pil', 'image_pil': c}, {'type': 'text', 'text': PROMPT}]}],
                         SamplingParams(temperature=0.0, max_tokens=min(512, 32 + 4 * math.ceil(w / max(1, h))), logprobs=0)))
            continue
        npw = max(1, len(l['pero'].split())); instr = (PURE if LINE_PROMPT == 'json_pure' else f'{PURE} The line has about {npw} words.') + FMT
        if LINE_PROMPT == 'json_hint': instr = f"Previous line: {l['prev']}\nAn automatic index read this line as: {l['pero']}\n\n{instr}"
        jobs.append((key, l, [{'role': 'system', 'content': PALEO}, {'role': 'user', 'content': [{'type': 'text', 'text': instr}, {'type': 'image_pil', 'image_pil': c}]}],
                     SamplingParams(temperature=0.0, max_tokens=min(1024, 48 + 4 * math.ceil(w / max(1, h)) + 8 * npw), logprobs=0,
                                    structured_outputs=StructuredOutputsParams(regex=WORDS_RE))))
st = dict(line_prompt=LINE_PROMPT, json_salvaged=0, lines=len(jobs), dash_normalised=0, homoglyph_folded_words=0, homoglyph_case_from_pero=0, be_to_6=0, pero_fallback_lines=0, loop_fallback=0, cap_trimmed=0, loop_len_only=0, loop_len_exempt_watermark=0, bytes_capped=0, tall_lines=N_TALL[0], bleed_fallback=0, qwen_alternatives=0, nonlatin_chars=0, nonlatin_lines=0, nonlatin_examples=[], qwen_words_inserted=0, pero_words_dropped_by_qwen=0, rebuild_eq_pero_raw=0, rebuild_eq_pero_alto=0, newline_guard=0, overlong_flag=0, repeat_stop=0, cap_hit=0, empty_fallback_pero=0, bleed=0, alternatives=0, words=0,
          words_1to1_geometry=0, words_proportional_geometry=0, wc_from_tokens=0, wc_fallback_line_mean=0)
peak = 0; wall = 0.0
if jobs:
    if os.environ.get('SERVICE_URL'):   # persistent vLLM server (models/bne/services/vllm_client.py): same prompts, sampling, logprobs
        sys.path.insert(0, os.path.join(os.path.join(HERE, '..', '..', 'models', 'bne'), 'services')); from vllm_client import ServiceLLM; llm = ServiceLLM(os.environ['SERVICE_URL'], MODEL)
    else:
      import fcntl as _fc   # parallel drivers: serialise vLLM engine start-up (concurrent memory profiling made one start fail)
      _lk = open(f'{ROOT}/bne/vllm_init.lock', 'w'); _fc.flock(_lk, _fc.LOCK_EX)
      from gpu_wait import wait_free as _wf; _wf(GU)   # room for this engine before it starts
      llm = LLM(model=MODEL, max_model_len=8192, gpu_memory_utilization=GU, max_num_seqs=int(os.environ.get('QWEN_MAX_SEQS', '64')), limit_mm_per_prompt={'image': 1})
      _fc.flock(_lk, _fc.LOCK_UN); _lk.close()
    TOK = llm.get_tokenizer()
    g = GpuPeak().start(); t = time.time(); outs = llm.chat([j[2] for j in jobs], [j[3] for j in jobs], use_tqdm=False); wall = time.time() - t; peak = g.stop()
    for (key, l, _, sp), o in zip(jobs, outs):
        c = o.outputs[0]; raw = c.text; st['cap_hit'] += c.finish_reason == 'length'
        toks = []; pieces = []   # (start, end, logprob) char spans of the sampled tokens in raw (by prefix-decoding the token ids)
        pos = 0; ids_ = list(c.token_ids); prevtxt = ''
        for n_t, (tid, lp) in enumerate(zip(ids_, c.logprobs or [])):
            cur = TOK.decode(ids_[:n_t + 1], skip_special_tokens=True); piece = cur[len(prevtxt):] if cur.startswith(prevtxt) else cur[len(prevtxt):]
            prevtxt = cur; L_ = lp.get(tid) if lp else None
            toks.append((pos, pos + len(piece), float(L_.logprob) if L_ else None)); pieces.append(piece); pos += len(piece)
        aligned = ''.join(pieces).rstrip() == raw.rstrip()   # token pieces reproduce the output text -> char spans are valid
        txt, off = raw, 0; jsp = None; guard = {}
        if LINE_PROMPT != 'current':   # JSON words: word texts + their char spans in raw (value strings after ':' inside the array)
            jsp = jwords(raw)
            if jsp is None: st['json_salvaged'] += 1; jsp = jwords(raw, salvage=True)
            for k_, (a_, b_, w_) in enumerate(jsp):
                m = REP.search(w_)
                if m: jsp[k_] = (a_, a_ + m.start() + 40, w_[:m.start() + 40]); st['repeat_stop'] += 1
            txt = ' '.join(w_ for _, _, w_ in jsp)
        m = REP.search(txt) if jsp is None else None
        if m: txt = txt[:m.start() + 40]; st['repeat_stop'] += 1
        if jsp is None and '\n' in txt.strip():
            segs = [(mm.start(), mm.group(0)) for mm in re.finditer(r'[^\n]+', txt) if mm.group(0).strip()]
            best = max(segs, key=lambda s: cer(s[1], l['pero'])) if l['pero'] else segs[0]
            off, txt = best; guard['newline'] = len(segs); st['newline_guard'] += 1
        lead = len(txt) - len(txt.lstrip()); off += lead; txt = txt.strip() if jsp is None else txt
        nd = sum(txt.count(c) for c in '\u4e00\u30fc\u2500\u2015\u2501\uff0d')
        if nd: txt = txt.translate(DASH); st['dash_normalised'] += nd
        txt, nb = BE6.subn('6', txt); st['be_to_6'] += nb   # Cyrillic б next to digits or '.' is a 6 (TOMO б. -> 6.)
        txt, nh, nc = homofold(txt, l['pero']); st['homoglyph_folded_words'] += nh; st['homoglyph_case_from_pero'] += nc
        gen = [c for c in nonlatin(txt) if c not in HOMO]   # genuine non-Latin letters left (CJK etc.)
        if gen and l['pero'].strip() and not nonlatin(l['pero']):
            l['fallback'] = True; st['pero_fallback_lines'] += 1   # PERO's text for this line; Qwen's words kept as qwen ALTERNATIVEs
        lr = loop_reasons(txt, l['pero'], c.finish_reason == 'length')   # repetition loop / runaway -> PERO's text (loop_guard.py)
        if lr == ['len>2xPERO+20'] and wm_classify(txt) in ('A', 'B'): lr = []; st['loop_len_exempt_watermark'] += 1   # PERO mangled a watermark
        if lr == ['len>2xPERO+20']: st['loop_len_only'] += 1
        if lr == ['cap_hit']:   # approved 16 Nov: content + runaway leader -> Qwen content + PERO's leader/tail (loop_guard.cap_trim)
            ct_ = cap_trim(txt, l['pero'])
            if ct_:
                n_content = len(re.findall(r'\S+', txt[:LEAD_TAIL.search(txt).start()])); txt = ct_; lr = []
                l['cap_tail_n'] = len(txt.split()) - n_content; guard['cap_trimmed'] = True; st['cap_trimmed'] += 1
        if lr:
            st['loop_fallback'] += 1; guard['loop'] = lr
            if not l.get('fallback'): l['fallback'] = True
        nl = nonlatin(txt)
        if nl:
            st['nonlatin_chars'] += len(nl); st['nonlatin_lines'] += 1
            if len(st['nonlatin_examples']) < 10: st['nonlatin_examples'].append(dict(page=key, line=l['id'], qwen=txt[:80], pero=l['pero'][:80], chars=[f'{c} {unicodedata.name(c, "?")}' for c in sorted(set(nl))][:4]))
        P = pages[key]
        if txt and P['cpp_median'] and len(txt) / max(1, l['box'][2]) > 2.5 * P['cpp_median'] and len(txt) > 1.8 * len(l['pero']) + 10:
            guard['overlong'] = True; st['overlong_flag'] += 1
        l['qwen'] = txt; l['guard'] = guard; l['wc'] = []
        for k_, mm in enumerate(re.finditer(r'\S+', txt)):
            a, b = (off + mm.start(), off + mm.end()) if jsp is None else jsp[k_][:2]
            lps = [lp for s, e, lp in toks if lp is not None and s < b and e > a] if aligned else []
            l['wc'].append(min(math.exp(v) for v in lps) if lps else None)
        if l.get('cap_tail_n'):   # cap_trim tail words come from PERO's reading: PERO's word confidence
            pw_ = [w_ for w_ in l['words']]
            for k_ in range(len(l['wc']) - l['cap_tail_n'], len(l['wc'])):
                tw = txt.split()[k_]; m_ = [w_ for w_ in pw_ if w_['text'] == tw and w_.get('wc') not in (None, '')]
                l['wc'][k_] = float(m_[-1]['wc']) if m_ else l['wc'][k_]
        if not aligned or any(v is None for v in l['wc']):
            allp = [lp for _, _, lp in toks if lp is not None]; fb = float(np.mean([math.exp(v) for v in allp])) if allp else 0.0
            st['wc_fallback_line_mean'] += sum(v is None for v in l['wc']); l['wc'] = [fb if v is None else v for v in l['wc']]
        st['wc_from_tokens'] += sum(1 for _ in l['wc'])


def rewrite(P, l):
    """One <String> per Qwen word. Every PERO word is mapped to exactly one Qwen word (order kept). Per Qwen word: if its mapped PERO words
    == [the Qwen word] -> no ALTERNATIVE; else one <ALTERNATIVE PURPOSE="pero WC=..."> per mapped PERO word (PERO order); none mapped ->
    empty <ALTERNATIVE PURPOSE="pero WC=0"></ALTERNATIVE> (Qwen inserted it). So PERO's line = per String (pero ALTERNATIVEs if any, else CONTENT)."""
    ns = P['ns']; q = lambda t: f'{{{ns}}}{t}'; tl = l['el']
    qw = l['qwen'].split(); pw = l['words']
    if not qw:
        return 'pero'
    if l.get('fallback'):   # keep PERO's Strings; Qwen's words become <ALTERNATIVE PURPOSE="qwen WC=..."> on the PERO word they fall on
        ps = [e for e in tl if qn(e) == 'String']
        if not ps: return 'pero'
        for k, w in enumerate(qw):
            s_ = ps[min(len(ps) - 1, k * len(ps) // len(qw))] if len(qw) != len(ps) else ps[k]
            if w == s_.get('CONTENT'): continue
            a_ = ET.SubElement(s_, q('ALTERNATIVE')); a_.set('PURPOSE', f"qwen WC={l['wc'][k]:.2f}"); a_.text = trunc_word(w); st['qwen_alternatives'] += 1
        st['words'] += len(ps)
        return 'pero_fallback'
    for ch in [e for e in tl if qn(e) in ('String', 'SP', 'HYP')]: tl.remove(ch)
    lx, ly, lw, lh = l['box']
    sm = difflib.SequenceMatcher(a=[fold(w['text']) for w in pw], b=[fold(w) for w in qw], autojunk=False)
    geo = [None] * len(qw); mapped = [[] for _ in qw]   # mapped[k] = PERO word indices assigned to Qwen word k
    for tag, i1, i2, j1, j2 in sm.get_opcodes():
        if tag in ('equal', 'replace') and (i2 - i1) == (j2 - j1):
            for k in range(j2 - j1):
                p = pw[i1 + k]; geo[j1 + k] = (p['x'], p['y'], p['w'], p['h'], '1to1'); mapped[j1 + k].append(i1 + k)
            continue
        if j2 > j1:   # proportional split of the PERO span of this block (or of the gap between neighbours)
            if i2 > i1: x0 = pw[i1]['x']; x1 = pw[i2 - 1]['x'] + pw[i2 - 1]['w']; ys = [(p['y'], p['h']) for p in pw[i1:i2]]
            else:
                x0 = pw[i1 - 1]['x'] + pw[i1 - 1]['w'] if i1 > 0 else lx; x1 = pw[i1]['x'] if i1 < len(pw) else lx + lw
                if x1 - x0 < 2 * (j2 - j1): x1 = x0 + 2 * (j2 - j1)
                ys = [(ly, lh)]
            y = min(a for a, _ in ys); hh = max(a + b for a, b in ys) - y
            n = sum(len(w) for w in qw[j1:j2]) + (j2 - j1 - 1); cur = x0
            for k in range(j1, j2):
                wd = (x1 - x0) * len(qw[k]) / max(1, n); geo[k] = (int(round(cur)), y, max(1, int(round(wd))), hh, 'prop'); cur += wd + (x1 - x0) / max(1, n)
            for i in range(i1, i2):   # each PERO word -> the Qwen word of this block it overlaps most (by centre)
                cx = pw[i]['x'] + pw[i]['w'] / 2
                k = min(range(j1, j2), key=lambda k: 0 if geo[k][0] <= cx <= geo[k][0] + geo[k][2] else min(abs(cx - geo[k][0]), abs(cx - geo[k][0] - geo[k][2])))
                mapped[k].append(i)
        else:   # PERO words Qwen dropped entirely -> nearest Qwen word (previous, else next)
            k = j1 - 1 if j1 > 0 else 0
            for i in range(i1, i2): mapped[k].append(i); st['pero_words_dropped_by_qwen'] += 1
    prev_end = None
    for k, w in enumerate(qw):
        x, y, wd, hh, how = geo[k]
        if prev_end is not None:
            sp = ET.SubElement(tl, q('SP')); sp.set('HPOS', str(prev_end)); sp.set('VPOS', str(y)); sp.set('WIDTH', str(max(0, x - prev_end)))
        s_ = ET.SubElement(tl, q('String')); s_.set('CONTENT', w); s_.set('HPOS', str(x)); s_.set('VPOS', str(y)); s_.set('WIDTH', str(wd)); s_.set('HEIGHT', str(hh))
        s_.set('WC', f"{l['wc'][k]:.4f}")
        mp = sorted(mapped[k])
        if not mp:
            a_ = ET.SubElement(s_, q('ALTERNATIVE')); a_.set('PURPOSE', 'pero WC=0'); a_.text = ''; st['qwen_words_inserted'] += 1
        elif [pw[i]['text'] for i in mp] != [w]:
            for i in mp:
                a_ = ET.SubElement(s_, q('ALTERNATIVE')); wcv = pw[i]['wc']
                a_.set('PURPOSE', f"pero WC={float(wcv) if wcv not in (None, '') else 0.0:.2f}"); a_.text = pw[i]['text']; st['alternatives'] += 1
        st['words'] += 1; st['words_1to1_geometry' if how == '1to1' else 'words_proportional_geometry'] += 1
        prev_end = x + wd
    return 'qwen'


def rebuild(tl):
    """a remote host's rule: per String take the pero ALTERNATIVE words if any, else CONTENT"""
    out = []
    for s_ in tl:
        if qn(s_) != 'String': continue
        alts = [a for a in s_ if qn(a) == 'ALTERNATIVE' and (a.get('PURPOSE') or '').startswith('pero')]
        out += [a.text for a in alts if a.text] if alts else [s_.get('CONTENT', '')]
    return ' '.join(out)


side = open(f'{A.od}/pero_lines.jsonl', 'w')
for key, P in pages.items():
    L = P['lines']
    rawf = f'{A.pero_raw_dir}/{key}.pero_raw.json' if A.pero_raw_dir else None
    RAW = json.load(open(rawf)) if rawf and os.path.exists(rawf) else {}
    for n_, l in enumerate(L):
        if 'qwen' not in l: l['qwen'] = ''; l['guard'] = {'not_read': True}; l['wc'] = []
        nb = [L[k]['pero'] for k in (n_ - 1, n_ + 1) if 0 <= k < len(L)]
        fq, fp = fold(l['qwen']), fold(l['pero'])
        if fq and any(len(fold(t)) >= 8 and fold(t) in fq and fold(t) not in fp for t in nb):
            st['bleed'] += 1; l['guard']['bleed'] = True
            # bleed fallback (Vicent): only when Qwen's line is also LONGER than PERO's (extra words), so repeated table rows never fire
            if len(l['qwen'].split()) > len(l['pero'].split()) and not l.get('fallback'):
                l['fallback'] = True; l['guard']['bleed_fallback'] = True; st['bleed_fallback'] += 1
        src = rewrite(P, l)
        if src == 'pero': st['empty_fallback_pero'] += 1
        raw = RAW.get(l['id'], l['pero']); rb = rebuild(l['el'])
        st['rebuild_eq_pero_raw'] += rb == raw; st['rebuild_eq_pero_alto'] += rb == l['pero']
        side.write(json.dumps(dict(line_id=l['id'], page_key=key, text=raw, qwen_text=l['qwen'], source=src, guard=l['guard']), ensure_ascii=False) + '\n')
    for e_ in P['tree'].getroot().iter():   # writer guard: no CONTENT / ALTERNATIVE text over 200 UTF-8 bytes
        t_ = qn(e_)
        if t_ == 'String' and e_.get('CONTENT'):
            v_, cut_ = cap_bytes(e_.get('CONTENT'))
            if cut_: e_.set('CONTENT', v_); st['bytes_capped'] += 1
        elif t_ == 'ALTERNATIVE' and e_.text:
            v_, cut_ = cap_bytes(e_.text)
            if cut_: e_.text = v_; st['bytes_capped'] += 1
    P['tree'].write(P['path'], encoding='utf-8', xml_declaration=True)
side.close()
st.update(pages=len(pages), wall_s=round(wall, 1), s_per_page=round(wall / max(1, len(pages)), 3), gpu_peak_mb=peak, model=MODEL, vllm=vllm.__version__, prompt=PROMPT if LINE_PROMPT == 'current' else LINE_PROMPT,
          token_cap='min(512, 32 + 4*ceil(w/h))', wc='min over the word tokens of exp(logprob)', geometry='PERO word box where 1:1, else PERO span split by character counts',
          crop='PERO polygon, PAD 1, no dilation, p90 fill' if CROP == 'polygon' else 'baseline band (crop d) from the v2 baseline + line box, nearest-baseline ownership, p90 fill', bleed_definition="Qwen output contains a neighbour line's PERO text (>= 8 chars, folded) not in its own PERO text")
st['textlines'] = sum(len(P['lines']) for P in pages.values())
st['rebuild_rate_vs_pero_raw'] = round(st['rebuild_eq_pero_raw'] / max(1, st['textlines']), 5); st['rebuild_rate_vs_pero_alto_words'] = round(st['rebuild_eq_pero_alto'] / max(1, st['textlines']), 5)
json.dump(st, open(f'{A.od}/qwen_lines_stats.json', 'w'), indent=1)
print('QWEN_LINES_DONE', json.dumps(st), flush=True)
