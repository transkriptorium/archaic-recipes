# source: archAIc printed-docs pipeline, runners/bne/describe_shard.py, copied verbatim
# edited: private default paths replaced by env
"""BNE production: illustration descriptions for one shard (venv: qwen_vllm). Usage: describe_shard.py <shard_out_dir> <shard.parquet> <theme>
For every <Illustration> in every page ALTO (v4.4) of the shard: one Qwen/Qwen3-VL-8B-Instruct call with prompt illus-desc-v1 exactly as in the pilot
(region crop at native resolution from the parquet page image; page text = the ALTO's lines in reading order, lines nearest the region first,
capped at 6000 chars; nearest figure_title TextBlock as caption; issue title + date). Greedy, max 400 tokens, all regions of the shard in one batch.
Per region also one lettering call ("transcribe any lettering visible in this image; output only the text, or nothing") -> region_text (null if none).
Grounding v2 (illus/grounding2.py) -> ungrounded / impossible_dates (flags only; [] when empty), grounding_version 2. REFLAG=1: re-flag an existing
descriptions.jsonl (region_text + grounding v2 + fresh generated_at; description text unchanged).
Writes <shard_out_dir>/descriptions.jsonl and <shard_out_dir>/descriptions_stats.json"""
import sys, os, io, json, time, glob, datetime, re
HERE = os.path.dirname(os.path.abspath(__file__)); RUN = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(HERE, '..', '..', 'models', 'bne')); from img_safe import open_rgb   # 21 Nov: tolerant image decode (IMAGE_TRUNCATED_OK)
sys.path.insert(0, RUN); sys.path.insert(0, os.path.join(RUN, 'illus')); sys.path.insert(0, HERE)
from common import GpuPeak, ROOT
from prompts import PROMPT, PIE, PROMPT_VERSION
from grounding2 import ground2, date_es   # grounding v2 (full page text + caption + region_text; word-level; PLACES table)
import pyarrow.parquet as pq
from lxml import etree as ET
from PIL import Image
import vllm
from vllm import LLM, SamplingParams
Image.MAX_IMAGE_PIXELS = None
od, path, theme = sys.argv[1], sys.argv[2], sys.argv[3]
DESC_WC = os.environ.get('DESC_WC') == '1'   # 18 Nov: per-word confidence (description_wc / region_text_wc, wc_source qwen-logprob); off until gd-main's OK
DESC_IMAGES = os.environ.get('DESC_IMAGES')   # 19 Nov, competition sets: page images from <dir>/<page_key>.* instead of the parquet
DESC_LANGS = json.load(open(os.environ['DESC_LANGS'])) if os.environ.get('DESC_LANGS') else {}   # {page_key: ISO 639-1}: language-aware prompt + lang field
LANG_NAMES = dict(en='English', nl='Dutch', cs='Czech', de='German', fr='French', it='Italian', pt='Portuguese', pl='Polish', la='Latin', sv='Swedish', da='Danish',
                  no='Norwegian', fi='Finnish', hu='Hungarian', ro='Romanian', sk='Slovak', sl='Slovenian', hr='Croatian', ru='Russian', es='Spanish')
PROMPT_LANG = ('This is an illustration from a page of «{titulo}».\n'
               '{pie}'
               'Text of the page (first the text nearest to the illustration, then the rest in reading order): «{texto}»\n'
               'Describe the illustration in 2–4 sentences in {lang_name}, relating it to the text of the page: what it represents, which article or '
               'advertisement it accompanies, and which people, places or objects named in the text appear in it. Describe only what can be seen in the image '
               'and what the caption or the page text state. Do not invent facts: if a name, a date or a place cannot be known from the image, the caption or '
               'the text, say in {lang_name} that it cannot be determined. Write the whole answer in {lang_name}.')
PIE_LANG = 'Caption of the illustration: «{c}».\n'
PROMPT_VERSION_LANG = 'illus-desc-v1-lang1'
# 21 Nov (Vicent): ZONES=1 -> the context of an illustration is limited to its separator zone (zones.py: printed rules partition the page), with one
# neutral sentence; a zone holding < MIN_ZONE_CHARS characters falls back to the whole-page context (mastheads, vignettes). Default OFF.
ZONES = os.environ.get('ZONES') == '1'; MIN_ZONE_CHARS = int(os.environ.get('MIN_ZONE_CHARS', '150')); PROMPT_VERSION_ZONE = 'illus-desc-v1-zone1'
ZONE_NOTE = ('La página está dividida por filetes impresos en anuncios o artículos independientes; solo el texto de este anuncio o artículo (el recuadro '
             'donde está la ilustración) se aplica a ella, no el de los recuadros vecinos.\n')
RESCORE = os.environ.get('RESCORE') == '1'   # 18 Nov: shipped shards: per-word wc by rescoring the stored text (prompt logprobs; wc_source qwen-rescore)
REFLAG = os.environ.get('REFLAG') == '1'   # re-flag existing descriptions.jsonl: only region_text + grounding v2 (+ fresh generated_at); description text unchanged
# Never downscale (Vicent): the context is raised instead. MAX_LEN = 49152 tokens (Qwen3-VL: one token per 32x32 px -> ~45 MP of crop with the
# 6000-char page text). Only a crop beyond that is downscaled to fit, and its record then carries "downscaled": true.
MAX_LEN = int(os.environ.get('DESC_MAX_LEN', '49152')); MAX_PX = (MAX_LEN - 4096) * 1024
RESIZED = [0]


def fit(c):
    w, h = c.size
    if w * h <= MAX_PX: return c, False
    f = (MAX_PX / (w * h)) ** 0.5; RESIZED[0] += 1
    return c.resize((max(1, int(w * f)), max(1, int(h * f))), Image.LANCZOS), True
MODEL = 'Qwen/Qwen3-VL-8B-Instruct'; GU = float(os.environ.get('DESC_GPU_UTIL', max(0.32, float(os.environ.get('GPU_UTIL', '0.30')))));   # 49152-token context needs ~7 GB KV
CTX_CAP = 6000
snap = glob.glob(f"{os.environ.get('HF_HOME', ROOT + '/models/hf')}/hub/models--Qwen--Qwen3-VL-8B-Instruct/snapshots/*"); REV = os.path.basename(snap[0]) if snap else None
qn = lambda e: e.tag.split('}')[-1]
box = lambda e: [int(float(e.get('HPOS'))), int(float(e.get('VPOS'))), int(float(e.get('HPOS'))) + int(float(e.get('WIDTH'))), int(float(e.get('VPOS'))) + int(float(e.get('HEIGHT')))]


def gap(a, b):
    dx = max(0, max(a[0], b[0]) - min(a[2], b[2])); dy = max(0, max(a[1], b[1]) - min(a[3], b[3])); return (dx * dx + dy * dy) ** 0.5


pages = {}
PAGES_ONLY = set(open(os.environ['PAGES_ONLY']).read().split()) if os.environ.get('PAGES_ONLY') else None   # 23 Nov: re-describe only these pages (re-emits)
for ap in sorted(glob.glob(f'{od}/*.alto.xml')):
    key = os.path.basename(ap)[:-len('.alto.xml')]
    if PAGES_ONLY is not None and key not in PAGES_ONLY: continue
    root = ET.parse(ap).getroot()
    ills = [e for e in root.iter() if qn(e) == 'Illustration']
    if not ills: continue
    lines = []; figt = []
    for b in root.iter():
        if qn(b) != 'TextBlock' or b.get('TYPE') == 'neighbour_page': continue   # 23 Nov: a strip of the facing page is not this page's context
        bl = [tl for tl in b if qn(tl) == 'TextLine']
        for tl in bl: lines.append(dict(text=' '.join(s.get('CONTENT', '') for s in tl if qn(s) == 'String'), bbox=box(tl), block=box(b)))
        if b.get('TYPE') == 'figure_title' and bl: figt.append(dict(text=' '.join(lines[-len(bl) + i]['text'] for i in range(len(bl))), bbox=box(b)))
    pages[key] = dict(full=' '.join(l_['text'] for l_ in lines), ills=[dict(id=e.get('ID'), label=e.get('TYPE'), bbox=box(e)) for e in ills], lines=lines, figt=figt)
jobs = []
def _rows():
    if DESC_IMAGES:   # competition sets: catalogue = the collection (COMP_TITLE), no date
        for key in sorted(pages):
            g = glob.glob(f'{DESC_IMAGES}/{key}.*')
            if g: yield key, Image.open(g[0]).convert('RGB'), os.environ.get('COMP_TITLE', theme), ''
        return
    f = pq.ParquetFile(path)
    for rg in range(f.metadata.num_row_groups):
        for r in f.read_row_group(rg, columns=['image', 'issue_uuid', 'page', 'issue_name', 'date']).to_pylist():
            key = f"{theme}__{r['issue_uuid']}__p{int(r['page']):04d}"
            if key not in pages: continue
            yield key, open_rgb(r['image']['bytes'], key)[0], r['issue_name'], r['date']   # 21 Nov: tolerant decode


if pages:
    for key, im, _iname, _date in _rows():
            r = dict(issue_name=_iname, date=_date); P = pages[key]
            if ZONES:   # zone of every line (by its block) and illustration
                import numpy as _np, zones as _Z
                _R, _W, _H = _Z.rules(_np.asarray(im), [il['bbox'] for il in P['ills']]); _lab, _s = _Z.zone_map(_R, _W, _H)
                for l_ in P['lines']: l_['zone'] = _Z.zone_of(_lab, _s, l_['block'])
                for il_ in P['ills']: il_['zone'] = _Z.zone_of(_lab, _s, il_['bbox'])
            for il in P['ills']:
                b = il['bbox']; rh = b[3] - b[1]; cap = None
                if P['figt']:
                    ft = min(P['figt'], key=lambda x: gap(x['bbox'], b))
                    if gap(ft['bbox'], b) <= max(150, 0.5 * rh) and ft['text'].strip(): cap = ft['text'].strip()
                PL = P['lines']; zoned = False
                if ZONES:
                    zl = [l for l in PL if l.get('zone') == il.get('zone')]
                    if sum(len(l['text']) for l in zl) >= MIN_ZONE_CHARS: PL = zl; zoned = True
                near = [l for l in PL if min(l['bbox'][2], b[2]) - max(l['bbox'][0], b[0]) > 0 and gap(l['bbox'], b) <= rh]
                near.sort(key=lambda l: gap(l['bbox'], b)); ids = {id(l) for l in near}
                txt = ' '.join(l['text'] for l in near + [l for l in PL if id(l) not in ids] if l['text'].strip())
                if len(txt) > CTX_CAP: txt = txt[:CTX_CAP].rsplit(' ', 1)[0] + ' …'
                titulo = r['issue_name'] or theme; fecha = str(r['date'])[:10]
                cr_, dn_ = fit(im.crop(tuple(b)))
                lang = DESC_LANGS.get(key)
                pr_ = (PROMPT_LANG.format(titulo=titulo, pie=PIE_LANG.format(c=cap) if cap else '', texto=txt, lang_name=LANG_NAMES.get(lang, lang)) if DESC_LANGS and lang
                       else PROMPT.format(titulo=titulo, fecha=fecha, pie=PIE.format(c=cap) if cap else '', texto=txt))
                if zoned: pr_ = pr_.replace('Texto de la página', ZONE_NOTE + 'Texto del anuncio o artículo', 1)
                jobs.append(dict(zoned=zoned, key=key, il=il, cap=cap, ctx=txt, titulo=titulo, fecha=fecha, full=P['full'], crop=cr_, downscaled=dn_, lang=lang, prompt=pr_))
ZN = (sum(1 for j in jobs if j.get('zoned')), sum(1 for j in jobs if ZONES and not j.get('zoned')))   # zone counters before any ZONES_ONLY filter
ZONES_ONLY = ZONES and os.environ.get('ZONES_ONLY') == '1'   # 21 Nov backfill of shipped shards: re-describe only the zoned regions (fallback ones keep their shipped record)
if ZONES_ONLY: jobs = [j for j in jobs if j.get('zoned')]
stats = dict(pages_with_illustrations=len(pages), regions=len(jobs), model=MODEL, model_revision=REV, prompt_version=PROMPT_VERSION, grounding_version=2, reflag=REFLAG)
LT_PROMPT = 'transcribe any lettering visible in this image; output only the text, or nothing'


def _lps(c): return [float(lp[tid].logprob) if lp and tid in lp else None for tid, lp in zip(c.token_ids, c.logprobs or [])]


def gen_wc(c, d, lt, rt):
    """description_wc / region_text_wc from the generation's own token logprobs (wc_source qwen-logprob); null where the decoded token stream
    does not reproduce the stored text"""
    from word_conf import words_wc
    tok = llm.get_tokenizer(); out = dict(wc_source='qwen-logprob', description_wc=None, region_text_wc=None)
    try: out['description_wc'] = words_wc(d, list(c.token_ids), _lps(c), tok, offset=len(c.text) - len(c.text.lstrip()))
    except Exception: pass
    if rt is not None and lt is not None:
        raw = lt.text
        try:
            if raw.strip() == rt: out['region_text_wc'] = words_wc(rt, list(lt.token_ids), _lps(lt), tok, offset=len(raw) - len(raw.lstrip()))
            else:   # clean_lt collapsed whitespace / cut a long repeat: words carried over in order where identical (else null)
                from word_conf import word_spans
                rw = words_wc(raw, list(lt.token_ids), _lps(lt), tok); rws = [raw[s_:e_] for s_, e_, _ in rw]; res = []; k = 0
                for s_, e_ in word_spans(rt):
                    w_ = rt[s_:e_]
                    while k < len(rws) and not rws[k].startswith(w_): k += 1
                    if k == len(rws): res = None; break
                    res.append([s_, e_, rw[k][2]]); k += 1
                out['region_text_wc'] = res
        except Exception: pass
    return out


def clean_lt(t):
    t = ' '.join((t or '').split())
    t = re.sub(r'(.)\1{20,}', r'\1' * 20, t)
    if not t or sum(c.isalnum() for c in t) < 2: return None
    if re.search(r'\b(no|not any|without)\b.{0,30}\b(lettering|text|letters|writing)\b', t, re.I) or t.strip(' .,-—"\'').lower() in ('nothing', 'none', 'nada', 'n/a'): return None
    return t


if jobs and RESCORE:   # same prompt + crop, the stored text as the assistant turn; text must decode byte-identically, else the shard is held
    from word_conf import words_wc
    sys.path.insert(0, os.path.join(os.path.join(HERE, '..', '..', 'models', 'bne'), 'services')); from vllm_client import ServiceLLM
    llm = ServiceLLM(os.environ.get('SERVICE_URL', 'http://127.0.0.1:8300'), MODEL); tok = llm.get_tokenizer()
    old = {}
    for l in open(f'{od}/descriptions.jsonl'): d_ = json.loads(l); old[(d_['page_key'], d_['region_id'])] = d_
    if len(old) != len(jobs): raise SystemExit(f'RESCORE_HOLD: {len(old)} records vs {len(jobs)} Illustrations')
    t = time.time(); recs = [old[(j['key'], j['il']['id'])] for j in jobs]
    sd = llm.score([[{'role': 'user', 'content': [{'type': 'image_pil', 'image_pil': j['crop']}, {'type': 'text', 'text': j['prompt']}]}] for j in jobs], [r_['description_es'] for r_ in recs])
    wall = time.time() - t; t = time.time()
    rti = [k for k, r_ in enumerate(recs) if r_.get('region_text')]
    sr = llm.score([[{'role': 'user', 'content': [{'type': 'image_pil', 'image_pil': jobs[k]['crop']}, {'type': 'text', 'text': LT_PROMPT}]}] for k in rti], [recs[k]['region_text'] for k in rti])
    # region_text was stored by clean_lt, which joins the lettering's lines with single spaces; the model wrote most multi-word lettering one
    # word per line, so the space-joined text is an unlikely token sequence. Score a newline-joined rendering as well; per word wc = max of the two.
    srn = llm.score([[{'role': 'user', 'content': [{'type': 'image_pil', 'image_pil': jobs[k]['crop']}, {'type': 'text', 'text': LT_PROMPT}]}] for k in rti],
                    ['\n'.join(recs[k]['region_text'].split(' ')) for k in rti])
    wall_lt = time.time() - t; srm = dict(zip(rti, sr)); srnm = dict(zip(rti, srn)); bad = []
    for k, (r_, (ids, lps)) in enumerate(zip(recs, sd)):
        try:
            if tok.decode(ids, skip_special_tokens=True) != r_['description_es']: raise ValueError('not byte-identical')
            r_['description_wc'] = words_wc(r_['description_es'], ids, lps, tok)
        except ValueError: bad.append((r_['page_key'], r_['region_id'], 'description'))
        r_['region_text_wc'] = None
        if k in srm:
            try:
                if tok.decode(srm[k][0], skip_special_tokens=True) != r_['region_text']: raise ValueError('not byte-identical')
                r_['region_text_wc'] = words_wc(r_['region_text'], srm[k][0], srm[k][1], tok)
                alt = '\n'.join(r_['region_text'].split(' '))
                if tok.decode(srnm[k][0], skip_special_tokens=True) == alt:
                    wn = words_wc(alt, srnm[k][0], srnm[k][1], tok)
                    if len(wn) == len(r_['region_text_wc']):
                        r_['region_text_wc'] = [[s_, e_, max(v_, n_[2]) if v_ is not None and n_[2] is not None else (v_ if n_[2] is None else n_[2])] for (s_, e_, v_), n_ in zip(r_['region_text_wc'], wn)]
            except ValueError: bad.append((r_['page_key'], r_['region_id'], 'region_text'))
        r_['wc_source'] = 'qwen-rescore'
    stats.update(rescore=True, wall_s=round(wall, 1), region_text_wall_s=round(wall_lt, 1), s_per_region=round((wall + wall_lt) / len(jobs), 3), mismatches=len(bad), mismatch_examples=bad[:5],
                 region_texts=len(rti), words=sum(len(r_.get('description_wc') or []) + len(r_.get('region_text_wc') or []) for r_ in recs))
    if bad:   # never ship a text that does not reproduce byte-identically: hold
        json.dump(stats, open(f'{od}/descriptions_rescore_stats.json', 'w'), indent=1); print('RESCORE_HOLD', json.dumps(stats), flush=True); sys.exit(2)
    with open(f'{od}/descriptions.jsonl.tmp', 'w') as fo:
        for l in open(f'{od}/descriptions.jsonl'):   # original record order, every other field unchanged
            d_ = json.loads(l); r_ = old[(d_['page_key'], d_['region_id'])]; fo.write(json.dumps(r_, ensure_ascii=False) + '\n')
    os.replace(f'{od}/descriptions.jsonl.tmp', f'{od}/descriptions.jsonl')
    json.dump(stats, open(f'{od}/descriptions_rescore_stats.json', 'w'), indent=1); print('RESCORE_DONE', json.dumps(stats), flush=True); sys.exit(0)
if jobs:
    old_rt = {}
    if REFLAG and os.environ.get('REUSE_RT') == '1':   # region_text already in the records (a previous re-flag): reuse it, no model call
        for l in open(f'{od}/descriptions.jsonl'):
            d_ = json.loads(l)
            if 'region_text' in d_: old_rt[(d_['page_key'], d_['region_id'])] = d_['region_text']
    reuse = REFLAG and len(old_rt) == len(jobs)
    if os.environ.get('SERVICE_URL') and not reuse:   # persistent vLLM server (models/bne/services/vllm_client.py)
        sys.path.insert(0, os.path.join(os.path.join(HERE, '..', '..', 'models', 'bne'), 'services')); from vllm_client import ServiceLLM; llm = ServiceLLM(os.environ['SERVICE_URL'], MODEL); _lk = None
    else:
      import fcntl as _fc   # parallel drivers: serialise vLLM engine start-up (concurrent memory profiling made one start fail)
      _lk = open(f'{ROOT}/bne/vllm_init.lock', 'w'); _fc.flock(_lk, _fc.LOCK_EX)
      from gpu_wait import wait_free as _wf; _wf(GU)   # room for this engine before it starts
      llm = None if reuse else LLM(model=MODEL, max_model_len=MAX_LEN, gpu_memory_utilization=GU, max_num_seqs=int(os.environ.get('DESC_MAX_SEQS', '32')), limit_mm_per_prompt={'image': 1})
      _fc.flock(_lk, _fc.LOCK_UN); _lk.close()
    g = GpuPeak().start(); t = time.time()
    if not REFLAG:
        outs = llm.chat([[{'role': 'user', 'content': [{'type': 'image_pil', 'image_pil': j['crop']}, {'type': 'text', 'text': j['prompt']}]}] for j in jobs],
                        SamplingParams(temperature=0.0, max_tokens=400, **({'logprobs': 0} if DESC_WC else {})), use_tqdm=False)
    wall = time.time() - t; t = time.time()
    lts = [None] * len(jobs) if reuse else llm.chat([[{'role': 'user', 'content': [{'type': 'image_pil', 'image_pil': j['crop']}, {'type': 'text', 'text': LT_PROMPT}]}] for j in jobs],
                                                    SamplingParams(temperature=0.0, max_tokens=128, **({'logprobs': 0} if DESC_WC else {})), use_tqdm=False)
    wall_lt = time.time() - t; peak = g.stop(); per = (wall + wall_lt) / len(jobs); now = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec='seconds')
    old = {}
    if REFLAG:
        for l in open(f'{od}/descriptions.jsonl'): d_ = json.loads(l); old[(d_['page_key'], d_['region_id'])] = d_
    n_flag_old = n_flag_new = 0
    with open(f'{od}/descriptions.jsonl.tmp', 'w') as fo:
        for k, (j, lt) in enumerate(zip(jobs, lts)):
            rt = old_rt[(j['key'], j['il']['id'])] if reuse else clean_lt(lt.outputs[0].text)
            src = ' '.join([j['titulo'], j['fecha'], date_es(j['fecha']), j['cap'] or '', j['full'], rt or ''])
            if REFLAG:
                rec = old[(j['key'], j['il']['id'])]; n_flag_old += bool(rec.get('ungrounded'))
                ung, imp = ground2(rec['description_es'], src)
                rec.update(ungrounded=ung, impossible_dates=imp, region_text=rt, grounding_version=2, generated_at=now)
            else:
                o = outs[k]; d = o.outputs[0].text.strip(); ung, imp = ground2(d, src)
                rec = dict(page_key=j['key'], region_id=j['il']['id'], bbox=j['il']['bbox'], structure_type=j['il']['label'], description_es=d,
                           caption=j['cap'], context_chars=len(j['ctx']), model=MODEL, model_revision=REV, prompt_version=PROMPT_VERSION_LANG if (DESC_LANGS and j['lang']) else (PROMPT_VERSION_ZONE if j.get('zoned') else PROMPT_VERSION),
                           generated_at=now, seconds=round(per, 3), tokens_in=len(o.prompt_token_ids), tokens_out=len(o.outputs[0].token_ids), **({'lang': j['lang']} if DESC_LANGS and j['lang'] else {}),
                           ungrounded=ung, impossible_dates=imp, region_text=rt, grounding_version=2, **({'downscaled': True} if j['downscaled'] else {}),
                           **({'zone_context': 'zone' if j.get('zoned') else 'page'} if ZONES else {}))
                if DESC_WC:
                    rec.update(gen_wc(o.outputs[0], d, lt.outputs[0] if lt is not None else None, rt)); stats['wc_null'] = stats.get('wc_null', 0) + (rec['description_wc'] is None) + (rt is not None and rec['region_text_wc'] is None)
            n_flag_new += bool(ung)
            fo.write(json.dumps(rec, ensure_ascii=False) + '\n')
    if REFLAG and len(old) != len(jobs): raise SystemExit(f'REFLAG: {len(old)} records vs {len(jobs)} Illustrations')
    os.replace(f'{od}/descriptions.jsonl.tmp', f'{od}/descriptions.jsonl')
    stats.update(wall_s=round(wall + wall_lt, 1), region_text_wall_s=round(wall_lt, 1), s_per_region=round(per, 3), gpu_peak_mb=peak, vllm=vllm.__version__,
                 flagged=n_flag_new, flagged_rate=round(n_flag_new / len(jobs), 4), **({'flagged_before_v1': n_flag_old} if REFLAG else {}))
else:
    open(f'{od}/descriptions.jsonl', 'w').close()
stats.update(zones=ZONES, min_zone_chars=MIN_ZONE_CHARS if ZONES else None, regions_zoned=ZN[0], regions_zone_fallback=ZN[1], zones_only=ZONES_ONLY)
stats['regions_downscaled'] = RESIZED[0]; stats['max_pixels'] = MAX_PX; stats['max_model_len'] = MAX_LEN
json.dump(stats, open(f'{od}/descriptions_stats.json' if not REFLAG else f'{od}/descriptions_reflag_stats.json', 'w'), indent=1)
print('DESCRIBE_DONE', json.dumps(stats), flush=True)
