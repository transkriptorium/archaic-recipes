#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["huggingface_hub", "transformers", "tokenizers", "pyarrow", "pillow", "lxml", "numpy", "shapely", "rapidfuzz"]
# ///
"""Record the BNE fixtures that archaic-recipes's parity tests replay. Runs on the GPU host (live layout :8501 and PERO :8401..).

  uv run oracle/record_fixtures.py --src <archAIc pipeline>/runners/bne --out fixtures/bne

--src is the bne runner dir of the archAIc printed-docs pipeline (alto_layout.py is imported from it).
Per page <pid> = <theme>__<issue_uuid>__p<NNNN>, under --out:
  pages/<pid>.jpg                    the page image
  recorded/<pid>.layout.json         :8501 response, verbatim
  recorded/<pid>.pero.json           :8401 response, verbatim ({alto, W, H, format, raw, ids, truncated})
  oracle/<pid>.merged.alto.xml       Python merge() then to_v4() on exactly those two responses
  oracle/<pid>.merge_stats.json      merge()'s returned stats
  shipped/<pid>.alto.xml             the live driver's final ALTO (--shipped <driver output dir>; run_bne5.py with DRY_PAGES=12 on these pages)
Idempotent: selection.json pins the 12 pages; existing files are kept.

Pass fixtures (Task 6), after the layout and PERO fixtures exist:
  uv run oracle/record_fixtures.py --src <bne runner dir> --out fixtures/bne --passes http://127.0.0.1:8700
Per page, calls services/pass_service.py (running on the GPU host: needs VLLM_URL, TATR_URL, LAYOUT_URL, PASS_PYTHON, PRINTAIC_ROOT) for every pass in recipe order
(layout_fix, read_lines, watermark, then the Python finalise, then abbr, tables, describe), each fed the previous step's ALTO, and saves
  recorded/<pid>.pass.<name>.json   the pass response verbatim ({alto, extra, stats})
  oracle/<pid>.final.alto.xml       the describe pass's ALTO (it already went through alto_engine.fix_file after watermark, fixed date)
  uv run oracle/record_fixtures.py --src <bne runner dir> --out fixtures/bne --models --proxy-listen 127.0.0.1:8310 --vllm http://127.0.0.1:8300 --passes http://127.0.0.1:8700
chain recording (Task 2): start the pass service with VLLM_URL=http://127.0.0.1:8310 (the proxy), TATR_URL=http://127.0.0.1:8601/table, PRINTAIC_ROOT=<data root>, LAYOUT_URL=http://127.0.0.1:8501 and PASS_PYTHON=<python of the vLLM venv, with transformers>, and no pass knob set; the recorder reads GET /_env and refuses to run on a wrong VLLM_URL or a non-default knob (--allow-env overrides). Starts at the committed oracle/<pid>.layoutfix.alto.xml (layout_fix is not re-run), then
read_lines, watermark, finalise, abbr, tables, describe through the proxy (oracle/record_proxy.py, started in-process), so every pass's input is the previous pass's recorded output. Per page it writes
  recorded/<pid>.<pass>.model_calls.json  for the five passes (watermark's is empty); recorded/<pid>.pass.<pass>.json; oracle/<pid>.final.alto.xml
  recorded/<pid>.<pass>.pieces.json       read_lines/abbr/tables: per response, the pieces cur[len(prev):] of the Python passes' loop, from transformers.AutoTokenizer (independent of the Rust tokenizer)
  oracle/<pid>.read_lines.pero_lines.json, oracle/<pid>.tables.after_pass.alto.xml, oracle/<pid>.describe.records.json
--dest <dir> sends the outputs elsewhere (inputs still come from --out) and --limit N records the first N pages: --dest <an empty dir> --limit 2 is the size estimate (a page is done when the destination holds its describe.model_calls.json; --force redoes it); it prints the extrapolation to 12 pages.
  uv run oracle/record_fixtures.py --src <bne runner dir> --layoutfix --layout-url http://127.0.0.1:8501/page   (Task 7; needs only the layout service, no PRINTAIC_ROOT)
runs Python layout_fix (services/passes/bne) with tier 2 against the live layout service behind a recording wrapper and saves, per page,
  recorded/<pid>.layoutfix_calls.json        each layout call in order: {box: crop box in page pixels, size, regions (or error)}
  oracle/<pid>.layoutfix.<part>.alto.xml     the tree after relabel, gutter, orphans, cleanup; oracle/<pid>.layoutfix.alto.xml = the final
  oracle/<pid>.layoutfix.stats.json          {stats, halves}
  uv run oracle/record_fixtures.py --src <bne runner dir> --finalise-oracle   (no services) writes oracle/<pid>.finalised.alto.xml:
the merged oracle through the same finalise, marking every third PERO line id; the transforms parity test replays it.
"""
import argparse, gzip, io, json, os, sys, tempfile, shutil, threading, urllib.request, types
from collections import Counter

REPO = 'ferjorosa/bne-hemeroteca-ocr-xix'
MIN_PAGE_SIDE = 32  # run_bne5: below this a page is degenerate and never reaches the services
FIXED_DATE = '2026-01-01T00:00:00'  # processingDateTime of the Qwen step in the oracle finalise (the Rust test pins the same value)
PASSES = ['layout_fix', 'read_lines', 'watermark', 'abbr', 'tables', 'describe']  # recipe order; finalise (alto_engine) runs between watermark and abbr, as in run_bne5


def post(url, data, pid):
    req = urllib.request.Request(url, data=data, headers={'X-Page-Id': pid, 'Content-Type': 'application/octet-stream'})
    r = json.load(urllib.request.urlopen(req, timeout=600))
    if 'error' in r:
        raise RuntimeError('service error: ' + r['error'])
    return r


def finalise_py(src, alto, pero_ids):
    """alto_engine.fix_file on a temp file with the clock pinned to FIXED_DATE; returns the file text."""
    import time
    sys.path.insert(0, src)
    import alto_engine
    real, time.strftime = time.strftime, lambda *_: FIXED_DATE
    tmp = tempfile.mkdtemp()
    try:
        p = f'{tmp}/x.alto.xml'; open(p, 'wb').write(alto.encode('utf-8'))
        alto_engine.fix_file(p, set(pero_ids))
        return open(p, 'rb').read().decode('utf-8')
    finally:
        time.strftime = real; shutil.rmtree(tmp)


def post_pass(url, name, pid, alto, image, pero=None, dump=False):
    b = '----archaic-recipes'; body = b''
    parts = [('alto', alto.encode('utf-8')), ('image', image), ('params', b'{"dump": true}' if dump else b'{}')] + ([('pero', json.dumps(pero).encode('utf-8'))] if pero is not None else [])
    for n, v in parts:
        body += f'--{b}\r\nContent-Disposition: form-data; name="{n}"\r\n\r\n'.encode() + v + b'\r\n'
    body += f'--{b}--\r\n'.encode()
    req = urllib.request.Request(f'{url}/pass/{name}', data=body, headers={'X-Page-Id': pid, 'Content-Type': f'multipart/form-data; boundary={b}'})
    return json.load(urllib.request.urlopen(req, timeout=1800))


def record_passes(a, pages):
    for c in pages:
        pid = pid_of(c); rec, orc = f'{a.out}/recorded', f'{a.out}/oracle'
        if os.path.exists(f'{orc}/{pid}.final.alto.xml'):
            continue
        image = open(f'{a.out}/pages/{pid}.jpg', 'rb').read(); pero = json.load(open(f'{rec}/{pid}.pero.json'))
        alto = open(f'{orc}/{pid}.merged.alto.xml', encoding='utf-8', newline='').read(); fallback = []
        for name in PASSES:
            r = post_pass(a.passes, name, pid, alto, image, pero if name == 'read_lines' else None)
            json.dump(r, open(f'{rec}/{pid}.pass.{name}.json', 'w'), ensure_ascii=False)
            alto = r['alto']
            if name == 'read_lines':
                fallback = r['extra']['pero_fallback_ids']
            if name == 'watermark':
                alto = finalise_py(a.src, alto, fallback)
        open(f'{orc}/{pid}.final.alto.xml', 'wb').write(alto.encode('utf-8'))
        print('passes recorded', pid, flush=True)


MODEL_PASSES = ['read_lines', 'watermark', 'abbr', 'tables', 'describe']  # the chain after layout_fix; each one's model calls are recorded (watermark makes none)
TOK_MODEL = 'Qwen/Qwen3-VL-8B-Instruct'


def pieces(tok, calls):
    """Per recorded response, the piece list of the passes' loop: cur = decode(ids[:n+1], skip_special_tokens=True); piece = cur[len(prev):]."""
    out = []
    for c in calls:
        ids = [int(t['token'].split(':', 1)[1]) for t in (c['response']['choices'][0].get('logprobs') or {}).get('content') or []]
        prev, ps = '', []
        for n in range(len(ids)):
            cur = tok.decode(ids[:n + 1], skip_special_tokens=True); ps.append(cur[len(prev):]); prev = cur
        out.append(ps)
    return out


# every env var the Python passes read, with its default (None = unset); the recording must run on these, or --allow-env. Prefixes: TG_*, TM_* (grid/matrix overrides) must be unset.
KNOBS = dict(
    ABBR_BLOCK='10', ABBR_CHUNK_PAGES='25', ABBR_COUNT_TOKENS='0', ABBR_DUMP=None, ABBR_INFLIGHT='3', ABBR_LANGS=None, ABBR_LORA_DIR='', ABBR_MIN_WC='0.5',
    ABBR_PROMPT_LAYOUT='r5', ABBR_SCHEMA='r5', ABBR_YIELD_OFF_HOURS='0-7', ABBR_YIELD_TO='', BC_BETWEEN_MAX='1', BC_CONT_GAP='1.8', BC_LEFT_FRAC='0.12',
    BC_MIN_AFTER='4', BC_MIN_GAP='300', BC_NEED='3', BC_RULE_BACK='3', BC_SPAN='0.5', BC_WIN='3', BG_CHAIN_ONLY='1', BG_INK_TOKENS='0', BG_OVERRIDE=None,
    BG_PEN_CC='1', BOOK_GATE_FREE='0.5', BOOK_GATE_LPR='8', BOOK_GATE_MULTI='0.5', BOOK_GRID='1', BOOK_GRID_PAD='0.12', BOOK_HRULE='0.5', BOOK_PAD='1.1',
    BOOK_ROW_RULES='1', BOOK_SPLIT='1', BOOK_VLM='1', CELL_FAIL_MAX='0.02', COMP_TITLE=None, CONT_DEBUG=None, CROP='polygon', DESC_LANGS=None,
    DESC_MAX_LEN='49152', DESC_MAX_SEQS='32', DESC_WC=None, EDGE_QUOTE_CONF='0.5', LINE_PROMPT='current', MIN_ZONE_CHARS='150', PAGES_ONLY=None,
    QUOTE_MIDDLE_FRAC='0.5', QWEN_MAX_SEQS='64', REFLAG=None, RESCORE=None, REUSE_RT=None, TABLE_BOOK_FRAME='1', TABLE_BOOK_K=None,
    TABLE_DEBUG=None, TABLE_GRID='matrix', TABLE_IMAGES_ARE_SAUVOLA=None, TABLE_INFO_OUT=None, TABLE_PER_LINE=None, TABLE_QWEN_PRIOR='1', TABLE_SAUVOLA=None,
    TABLE_TEXT='line', TABLE_TIGHT='1', TALL_LINE='2.0', TALL_WIDEN='1.0', T_MIN_LINES='20', TM_DEBUG_ROWS=None, TM_TPL_BTOL='0.06', TM_TPL_WIN='0.03',
    VLM_CACHE='', VLM_MODEL='Qwen/Qwen3-VL-8B-Instruct', VLM_SIDE='1280', VLM_WORKERS='4', YIELD_ONLY_WHILE_TRAINING='1', ZONES=None, ZONES_ONLY=None,
)


RECORD = ('VLLM_URL', 'TATR_URL', 'PAGES', 'SETS', 'PASS_CONCURRENCY', 'SERVICE_CONC')   # written to the manifest, not guarded (they do not change what the passes compute)


def env_state(env):
    """(effective values of the knobs in `env`, the ones that differ from the default). Any TG_*, TM_*, BG_* var outside KNOBS counts as differing."""
    eff = {k: env.get(k, d) for k, d in KNOBS.items()}
    eff.update({k: v for k, v in env.items() if k.startswith(('TG_', 'TM_', 'BG_')) and k not in KNOBS})
    return eff, {k: v for k, v in eff.items() if v != KNOBS.get(k)}


def pass_env(a):
    """The pass service's own environment (GET /_env), which is what the passes run with."""
    try:
        return json.load(urllib.request.urlopen(a.passes.rstrip('/') + '/_env', timeout=30))
    except Exception as e:
        sys.exit(f'cannot read {a.passes}/_env ({e!r}): is the pass service up and current?')


def manifest(a, penv):
    import subprocess
    eff, _ = env_state(penv)
    eff.update({k: penv.get(k) for k in RECORD})
    try:
        vllm = json.load(urllib.request.urlopen(a.vllm.rstrip('/') + '/version', timeout=30)).get('version')
    except Exception:
        vllm = None
    try:
        from huggingface_hub import snapshot_download
        rev = os.path.basename(snapshot_download(TOK_MODEL, local_files_only=True))
    except Exception:
        rev = None
    sha = subprocess.run(['git', 'rev-parse', 'HEAD'], capture_output=True, text=True).stdout.strip() or None
    return dict(env=eff, vllm_version=vllm, model=TOK_MODEL, model_snapshot=rev, git_sha=sha)


def record_models(a, pages):
    import record_proxy
    penv = pass_env(a)
    for k in ('PRINTAIC_ROOT', 'TATR_URL', 'VLLM_URL'):
        if not penv.get(k):
            sys.exit(f'the pass service has no {k} set')
    if penv['VLLM_URL'].rstrip('/').split('//')[-1] != a.proxy_listen:
        sys.exit(f"the pass service's VLLM_URL is {penv['VLLM_URL']}, not the proxy {a.proxy_listen}")
    odd = {**env_state(os.environ)[1], **env_state(penv)[1]}   # the recorder's and the pass service's env
    if odd and not a.allow_env:
        sys.exit(f'refusing to record: these pass env vars differ from the defaults (use --allow-env to record anyway): {odd}')
    dest = a.dest or a.out; rec, orc = f'{dest}/recorded', f'{dest}/oracle'
    os.makedirs(rec, exist_ok=True); os.makedirs(orc, exist_ok=True)
    json.dump(manifest(a, penv), open(f'{rec}/manifest.json', 'w'), indent=1)
    proxy = record_proxy.Proxy(a.vllm, rec, a.keep_images)
    srv = record_proxy.make_server(a.proxy_listen, proxy); threading.Thread(target=srv.serve_forever, daemon=True).start()
    from transformers import AutoTokenizer
    tok = AutoTokenizer.from_pretrained(TOK_MODEL)
    scope = pages[:a.limit]; recorded = 0
    for c in scope:
        pid = pid_of(c)
        if os.path.exists(f'{rec}/{pid}.describe.model_calls.json') and not a.force:   # written last: it marks the page done
            continue
        image = open(f'{a.out}/pages/{pid}.jpg', 'rb').read(); pero = json.load(open(f'{a.out}/recorded/{pid}.pero.json'))
        alto = open(f'{a.out}/oracle/{pid}.layoutfix.alto.xml', encoding='utf-8', newline='').read(); fallback = []
        for name in MODEL_PASSES:
            proxy.set_scope(pid, name)
            r = post_pass(a.passes, name, pid, alto, image, pero if name == 'read_lines' else None, dump=True)
            path = proxy.flush()[0] if name != 'describe' else None; extra = r['extra']
            if name == 'read_lines':
                json.dump(extra.pop('pero_lines'), open(f'{orc}/{pid}.read_lines.pero_lines.json', 'w'), ensure_ascii=False)
                fallback = extra['pero_fallback_ids']
            if name == 'tables':
                open(f'{orc}/{pid}.tables.after_pass.alto.xml', 'wb').write(extra.pop('after_pass').encode('utf-8'))
            if name == 'describe':
                json.dump(extra['descriptions'], open(f'{orc}/{pid}.describe.records.json', 'w'), ensure_ascii=False)
            if name in ('read_lines', 'abbr', 'tables'):
                json.dump(pieces(tok, json.load(open(path))), open(f'{rec}/{pid}.{name}.pieces.json', 'w'), ensure_ascii=False)
            json.dump(r, open(f'{rec}/{pid}.pass.{name}.json', 'w'), ensure_ascii=False)
            alto = r['alto']
            if name == 'watermark':
                alto = finalise_py(a.src, alto, fallback)
        open(f'{orc}/{pid}.final.alto.xml', 'wb').write(alto.encode('utf-8'))
        proxy.flush(); recorded += 1   # describe's model calls, the done marker
        print('models recorded', pid, flush=True)
    files = [f'{rec}/{c_}.{n}.model_calls.json' for c_ in map(pid_of, scope) for n in MODEL_PASSES]
    missing = [f for f in files if not os.path.exists(f)]
    if missing:
        sys.exit(f'FAILED: {len(missing)} of {len(files)} model_calls files missing, e.g. {missing[0]}')
    for n in ('read_lines', 'abbr', 'tables', 'describe'):   # an empty pass over every page means the pass service does not talk to the proxy
        if not any(json.load(open(f'{rec}/{pid_of(c_)}.{n}.model_calls.json')) for c_ in scope):
            sys.exit(f'FAILED: no model call recorded for {n} on any page: is the pass service started with VLLM_URL pointing at the proxy?')
    sizes = {os.path.basename(f): (os.path.getsize(f), len(gzip.compress(open(f, 'rb').read()))) for f in files}
    raw, gz = (sum(v[i] for v in sizes.values()) for i in (0, 1)); k = len(scope) or 1
    print(f'{recorded} pages recorded now; model_calls.json for {len(scope)} pages: {raw / 1e6:.1f} MB raw, {gz / 1e6:.1f} MB gzipped; for {len(pages)} pages: {raw * len(pages) / k / 1e6:.1f} MB raw, {gz * len(pages) / k / 1e6:.1f} MB gzipped (above 15 MB: gzip the files)')
    srv.shutdown()


def finalise_oracle(a, pages):
    for c in pages:
        pid = pid_of(c)
        ids = json.load(open(f'{a.out}/recorded/{pid}.pero.json'))['ids']
        alto = open(f'{a.out}/oracle/{pid}.merged.alto.xml', encoding='utf-8', newline='').read()
        open(f'{a.out}/oracle/{pid}.finalised.alto.xml', 'wb').write(finalise_py(a.src, alto, ids[::3]).encode('utf-8'))


def record_layoutfix(a, pages):
    """Python layout_fix with tier 2 on each merged oracle, the live layout service behind a recording wrapper."""
    from layoutfix_oracle import run_parts, load_image, recording
    sys.path.insert(0, a.src_passes)
    import layout_fix as LF
    for c in pages:
        pid = pid_of(c); orc = f'{a.out}/oracle'
        if os.path.exists(f'{orc}/{pid}.layoutfix.stats.json'):
            continue
        im, layout, calls = recording(load_image(f'{a.out}/pages/{pid}.jpg'), LF.layout_client(a.layout_url))
        final, stats, halves, dumps = run_parts(a.src_passes, f'{orc}/{pid}.merged.alto.xml', im, layout)
        json.dump(calls, open(f'{a.out}/recorded/{pid}.layoutfix_calls.json', 'w'), ensure_ascii=False, indent=1)
        for part, b in dumps.items():
            open(f'{orc}/{pid}.layoutfix.{part}.alto.xml', 'wb').write(b)
        open(f'{orc}/{pid}.layoutfix.alto.xml', 'wb').write(final)
        json.dump(dict(stats=stats, halves=halves), open(f'{orc}/{pid}.layoutfix.stats.json', 'w'), indent=1)  # written last: it marks the page done
        print('layoutfix recorded', pid, len(calls), 'layout calls', flush=True)


def candidates(n_titles, per_issue, max_shards):
    """Pre-1900 pages of n_titles issues with different titles, spread over each issue."""
    import pyarrow.parquet as pq
    from huggingface_hub import HfApi, hf_hub_download
    shards = sorted(f for f in HfApi().list_repo_files(REPO, repo_type='dataset') if f.startswith('data/') and f.endswith('.parquet'))[:max_shards]
    picked = {}  # issue_name -> (shard path, issue_uuid, [pages])
    for s in shards:
        if len(picked) >= n_titles:
            break
        path = hf_hub_download(REPO, s, repo_type='dataset')
        t = pq.read_table(path, columns=['issue_uuid', 'issue_name', 'page', 'date']).to_pylist()
        for r in t:
            if str(r['date']) < '1900-01-01' and r['issue_name'] not in picked and len(picked) < n_titles:
                picked[r['issue_name']] = (path, s, r['issue_uuid'], [])
        for r in t:
            for name, (p, _, uuid, pages) in picked.items():
                if p == path and r['issue_uuid'] == uuid and name == r['issue_name'] and str(r['date']) < '1900-01-01':
                    pages.append(int(r['page']))
    out = []
    for name, (path, s, uuid, pages) in picked.items():
        pages = sorted(pages); step = max(1, len(pages) // per_issue)
        theme = os.path.basename(s)[:-len('.parquet')].rsplit('-', 3)[0]
        out += [dict(shard=path, theme=theme, issue_uuid=uuid, issue_name=name, page=p) for p in pages[::step][:per_issue]]
    return out


def load_images(cands):
    import pyarrow.parquet as pq
    want = {(c['issue_uuid'], c['page']): c for c in cands}
    for path in sorted({c['shard'] for c in cands}):
        f = pq.ParquetFile(path)
        for rg in range(f.metadata.num_row_groups):
            for r in f.read_row_group(rg, columns=['image', 'issue_uuid', 'page']).to_pylist():
                c = want.get((r['issue_uuid'], int(r['page'])))
                if c is not None:
                    c['bytes'] = r['image']['bytes']
    return cands


def pid_of(c):
    return f"{c['theme']}__{c['issue_uuid']}__p{c['page']:04d}"


def select(cands, layout_url, n):
    """Mix per the plan: a table, a figure, an advert-like page (most regions), the tiniest non-degenerate page, then fill across titles."""
    from PIL import Image
    info = []
    for c in cands:
        w, h = Image.open(io.BytesIO(c['bytes'])).size
        if min(w, h) < MIN_PAGE_SIDE:
            continue
        labels = Counter(r['label'] for r in post(layout_url, c['bytes'], pid_of(c))['regions'])
        info.append(dict(c=c, area=w * h, labels=labels, n=sum(labels.values())))
    chosen = []
    def take(key):
        for i in sorted((i for i in info if i['c'] not in [x['c'] for x in chosen]), key=key):
            chosen.append(i); return
    take(lambda i: -i['labels']['table'])
    take(lambda i: -(i['labels']['image'] + i['labels']['chart']))
    take(lambda i: -i['n'])
    take(lambda i: i['area'])
    by_title = {}
    for i in info:
        by_title.setdefault(i['c']['issue_name'], []).append(i)
    while len(chosen) < n and any(by_title.values()):
        for lst in by_title.values():
            while lst and lst[0]['c'] in [x['c'] for x in chosen]:
                lst.pop(0)
            if lst and len(chosen) < n:
                chosen.append(lst.pop(0))
    return [i['c'] for i in chosen[:n]]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--src', required=True, help='bne runner dir holding alto_layout.py')
    ap.add_argument('--out', default='fixtures/bne')
    ap.add_argument('--layout-url', default='http://127.0.0.1:8501/page')
    ap.add_argument('--pero-url', default='http://127.0.0.1:8401/page')
    ap.add_argument('--shipped', help='driver output dir with <pid>.alto.xml (run_bne5.py DRY_PAGES=12 on the pages in selection.json)')
    ap.add_argument('--passes', metavar='URL', help='pass_service base URL: record every pass response and the final oracle (needs layout/PERO fixtures)')
    ap.add_argument('--models', action='store_true', help='with --passes: chain-record the model calls through the recording proxy (see above)')
    ap.add_argument('--proxy-listen', default='127.0.0.1:8310'); ap.add_argument('--vllm', default='http://127.0.0.1:8300')
    ap.add_argument('--dest', help='--models: write the outputs here instead of --out'); ap.add_argument('--limit', type=int, help='--models: only the first N pages')
    ap.add_argument('--force', action='store_true', help='--models: re-record pages already recorded in the destination'); ap.add_argument('--allow-env', action='store_true', help='--models: record although pass env knobs differ from the defaults')
    ap.add_argument('--keep-images', help='--models: also write each request PNG here')
    ap.add_argument('--finalise-oracle', action='store_true', help='no services: write oracle/<pid>.finalised.alto.xml from the merged oracle')
    ap.add_argument('--layoutfix', action='store_true', help='record layout_fix tier-2 calls and per-part oracles (needs --layout-url)')
    ap.add_argument('--src-passes', default='services/passes/bne', help='dir holding layout_fix.py / layout_cleanup.py (the copies in this repo)')
    ap.add_argument('--pages', type=int, default=12)
    ap.add_argument('--max-shards', type=int, default=40)
    a = ap.parse_args()
    sys.path.insert(0, a.src)
    if a.passes or a.finalise_oracle or a.layoutfix:
        pages = json.load(open(f'{a.out}/selection.json'))
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        if a.layoutfix:
            return record_layoutfix(a, pages)
        if a.models:
            return record_models(a, pages)
        return record_passes(a, pages) if a.passes else finalise_oracle(a, pages)
    from alto_layout import merge, to_v4
    for d in ('pages', 'recorded', 'oracle', 'shipped'):
        os.makedirs(f'{a.out}/{d}', exist_ok=True)
    sel_path = f'{a.out}/selection.json'
    sel = json.load(open(sel_path)) if os.path.exists(sel_path) else None
    if sel is None:
        pages = select(load_images(candidates(3, 24, a.max_shards)), a.layout_url, a.pages)
        json.dump([{k: v for k, v in c.items() if k not in ('bytes', 'shard')} for c in pages], open(sel_path, 'w'), indent=1)
    else:
        pages = sel
    done = skipped = 0
    for c in pages:
        pid = pid_of(c)
        jpg, lp, pp, op = f'{a.out}/pages/{pid}.jpg', f'{a.out}/recorded/{pid}.layout.json', f'{a.out}/recorded/{pid}.pero.json', f'{a.out}/oracle/{pid}.merged.alto.xml'
        if all(os.path.exists(p) for p in (jpg, lp, pp, op)):
            skipped += 1
        else:
            if 'bytes' not in c:  # reselect from the same shards to fetch this page's bytes
                keys = {(x['issue_uuid'], x['page']) for x in pages}
                pool = {(x['issue_uuid'], x['page']): x for x in load_images([x for x in candidates(3, 10**6, a.max_shards) if (x['issue_uuid'], x['page']) in keys])}
                c['bytes'] = pool[(c['issue_uuid'], c['page'])]['bytes']
            open(jpg, 'wb').write(c['bytes'])
            lay = json.load(open(lp)) if os.path.exists(lp) else post(a.layout_url, c['bytes'], pid)
            pr = json.load(open(pp)) if os.path.exists(pp) else post(a.pero_url, c['bytes'], pid)
            json.dump(lay, open(lp, 'w'), ensure_ascii=False); json.dump(pr, open(pp, 'w'), ensure_ascii=False)
            tmp = tempfile.mkdtemp(); ap_ = f'{tmp}/x.alto.xml'; open(ap_, 'w', encoding='utf-8').write(pr['alto'])
            stub = types.SimpleNamespace(regions=[types.SimpleNamespace(lines=[types.SimpleNamespace(id=i, transcription=pr['raw'][i]) for i in pr['ids']])])
            st = merge(ap_, lay['regions'], pr['W'], pr['H'], page_layout=stub); to_v4(ap_)  # run_bne5.stage1, verbatim
            shutil.copy(ap_, op); shutil.rmtree(tmp)
            json.dump(st, open(f'{a.out}/oracle/{pid}.merge_stats.json', 'w'), indent=1)
            done += 1
        if a.shipped and os.path.exists(f'{a.shipped}/{pid}.alto.xml'):
            shutil.copy(f'{a.shipped}/{pid}.alto.xml', f'{a.out}/shipped/{pid}.alto.xml')
    shipped = len([f for f in os.listdir(f'{a.out}/shipped') if f.endswith('.alto.xml')])
    print(f'pages={len(pages)} recorded_now={done} already_present={skipped} shipped_alto={shipped}/{len(pages)}')


if __name__ == '__main__':
    main()
