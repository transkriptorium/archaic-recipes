"""POST /pass/{name}: multipart `alto` (text) + `image` (bytes) + `params` (JSON) -> {"alto", "extra", "stats"}. GET /health.
Thin wrapper over the archAIc printed-docs passes copied in passes/. layout_fix and watermark run in-process; the vLLM / TATR passes run their own CLI
(unchanged) in PASS_PYTHON (the vLLM venv) over a one-page temp dir. params: {key, theme, env:{...}, lf:{...}, pero_raw:{...}}; key defaults to the X-Page-Id header, theme to its first `__` part, pero_raw to the `raw` of an optional `pero` part (the PERO response); read_lines also returns extra.pero_fallback_ids
(env = the passes' own env knobs, e.g. ZONES=1, TABLES-pass TABLE_TEXT; lf = layout_fix.params overrides). Env: PASS_CONCURRENCY (per pass, default 2), VLLM_URL, TATR_URL, LAYOUT_URL, PASS_PYTHON."""
import io, json, os, re, subprocess, sys, tempfile, threading, traceback
from email.parser import BytesParser
from email.policy import HTTP
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BNE = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'passes', 'bne')
sys.path.insert(0, BNE)
import layout_fix as LF  # noqa: E402
import watermark as WM  # noqa: E402

# pass -> (env var holding its service URL, or None when it needs none)
NEEDS = {'layout_fix': None, 'watermark': None, 'read_lines': 'VLLM_URL', 'abbr': 'VLLM_URL', 'tables': 'TATR_URL', 'describe': 'VLLM_URL'}


_SEMS, _SL = {}, threading.Lock()
def _sem(name):  # per-pass cap on concurrent requests (each spawns a subprocess), PASS_CONCURRENCY, default 2
    with _SL: return _SEMS.setdefault(name, threading.BoundedSemaphore(int(os.environ.get('PASS_CONCURRENCY', '2'))))


def _sub(script, args, env_extra, params):
    env = {k: v for k, v in os.environ.items() if k != 'LD_LIBRARY_PATH'}
    if os.environ.get('VLLM_URL'): env['SERVICE_URL'] = os.environ['VLLM_URL']
    root = os.environ['PRINTAIC_ROOT']   # passes/common.py exits without it; HOME and HF_HOME are what the shipped driver gave these scripts
    env.setdefault('HOME', f'{root}/home'); env.setdefault('HF_HOME', f'{root}/models/hf')
    env.update(env_extra); env.update({k: str(v) for k, v in (params.get('env') or {}).items()})
    r = subprocess.run([os.environ.get('PASS_PYTHON', sys.executable), '-I', os.path.join(BNE, script), *args], capture_output=True, text=True, env=env)
    if r.returncode: raise RuntimeError(f'{script} exit {r.returncode}: {r.stderr[-800:]}')
    return r.stdout


def _json(p):
    return json.load(open(p)) if os.path.exists(p) else {}


def run_pass(name, alto, image, params):
    key = params.get('key') or 'page'; theme = params.get('theme') or key.split('__')[0]   # the handler defaults key to X-Page-Id (<theme>__<uuid>__pNNNN)
    with tempfile.TemporaryDirectory() as d:
        od, imgs = f'{d}/od', f'{d}/img'; os.makedirs(od); os.makedirs(imgs)
        ap = f'{od}/{key}.alto.xml'; open(ap, 'w', encoding='utf-8').write(alto)
        open(f'{imgs}/{key}.jpg', 'wb').write(image)
        extra, stats = {}, {}
        if name == 'layout_fix':
            from PIL import Image
            layout = LF.layout_client(os.environ['LAYOUT_URL'].rstrip('/') + '/page') if os.environ.get('LAYOUT_URL') else None   # tier 2 needs LAYOUT_URL
            stats, halves = LF.fix_page_file(ap, Image.open(io.BytesIO(image)).convert('RGB'), layout=layout, P=LF.params(**(params.get('lf') or {})))
            extra['halves'] = halves
        elif name == 'watermark':
            stats = WM.run(od)
        elif name == 'read_lines':
            ld = f'{d}/ld'; os.makedirs(ld); json.dump(params.get('pero_raw') or {}, open(f'{ld}/{key}.pero_raw.json', 'w'))
            _sub('qwen_lines_svc.py', [od, '--images', imgs, '--theme', theme, '--pero-raw-dir', ld], {}, params)
            stats = _json(f'{od}/qwen_lines_stats.json')
            pl = f'{od}/pero_lines.jsonl'   # alto_engine's PROCESSINGREFS input: lines whose text fell back to PERO
            if params.get('dump'): extra['pero_lines'] = [json.loads(l) for l in open(pl, encoding='utf-8') if l.strip()] if os.path.exists(pl) else []   # recorder only
            extra['pero_fallback_ids'] = [r['line_id'] for r in map(json.loads, open(pl, encoding='utf-8')) if r.get('source') != 'qwen'] if os.path.exists(pl) else []
        elif name == 'abbr':
            _sub('abbr_pass.py', [od, '--images', imgs, '--theme', theme], {}, params); stats = _json(f'{od}/abbr_stats.json')
        elif name == 'tables':
            _sub('table_pass.py', [od, '--images', imgs, '--theme', theme], {'TABLE_TEXT': 'line'}, params)   # run_bne5's TABLES settings
            if params.get('dump'): extra['after_pass'] = open(ap, encoding='utf-8').read()   # recorder only: the tree between table_pass and table_comillas
            _sub('table_comillas.py', [od], {}, params)
            stats = dict(_json(f'{od}/table_stats.json'), comillas=_json(f'{od}/comillas_stats.json'))
        elif name == 'describe':
            _sub('describe_shard.py', [od, '-', theme], {'DESC_IMAGES': imgs}, params); stats = _json(f'{od}/descriptions_stats.json')
            extra['descriptions'] = [json.loads(l) for l in open(f'{od}/descriptions.jsonl') if l.strip()] if os.path.exists(f'{od}/descriptions.jsonl') else []
        return open(ap, encoding='utf-8').read(), extra, stats


def read_body(h):
    """The request body; http.server does not de-chunk, and reqwest-style clients may send Transfer-Encoding: chunked."""
    if 'chunked' not in (h.headers.get('Transfer-Encoding') or '').lower():
        return h.rfile.read(int(h.headers.get('Content-Length') or 0))
    out = b''
    while True:
        n = int(h.rfile.readline().split(b';')[0].strip() or b'0', 16)
        if n == 0:
            while h.rfile.readline().strip(): pass   # trailers, up to the blank line
            return out
        out += h.rfile.read(n); h.rfile.readline()


class H(BaseHTTPRequestHandler):
    def _send(self, code, obj):
        b = json.dumps(obj, ensure_ascii=False).encode(); self.send_response(code)
        self.send_header('Content-Type', 'application/json'); self.send_header('Content-Length', str(len(b))); self.end_headers(); self.wfile.write(b)

    def do_GET(self):
        if self.path == '/health': self._send(200, {'ok': True, 'passes': list(NEEDS)})
        elif self.path == '/_env': self._send(200, {k: v for k, v in os.environ.items() if re.fullmatch(r'[A-Z][A-Z0-9_]*', k) and not re.search(r'TOKEN|KEY|SECRET|PASSWORD', k)})   # the recorder checks the passes' knobs
        else: self._send(404, {'error': 'not_found'})

    def do_POST(self):
        body = read_body(self)
        name = self.path[len('/pass/'):] if self.path.startswith('/pass/') else None
        if name not in NEEDS: return self._send(404, {'error': 'unknown_pass'})
        url_env = NEEDS[name]
        if url_env and not os.environ.get(url_env): return self._send(503, {'error': 'service_unavailable', 'pass': name})
        try:
            msg = BytesParser(policy=HTTP).parsebytes(b'Content-Type: ' + self.headers['Content-Type'].encode() + b'\r\n\r\n' + body)
            parts = {p.get_param('name', header='content-disposition'): p.get_payload(decode=True) for p in msg.iter_parts()}
            alto, image = parts['alto'].decode('utf-8'), parts['image']; params = (json.loads(parts['params'] or b'{}') if 'params' in parts else None) or {}   # a recipe node without params sends `null`
            params.setdefault('key', self.headers.get('X-Page-Id'))
            if params['key'] is not None:   # the key becomes a file name in the temp dir
                if '..' in str(params['key']): return self._send(400, {'error': 'bad_request', 'detail': 'bad page key'})
                params['key'] = re.sub(r'[^A-Za-z0-9._-]', '_', str(params['key']))
            if 'pero' in parts: params['pero_raw'] = json.loads(parts['pero'])['raw']   # the PERO service's response, as wired by the recipe
        except Exception as e:
            return self._send(400, {'error': 'bad_request', 'detail': repr(e)[:300]})
        try:
            with _sem(name): a, extra, stats = run_pass(name, alto, image, params)
        except Exception as e:
            traceback.print_exc(); return self._send(500, {'error': 'pass_failed', 'pass': name, 'detail': str(e)[-800:]})
        self._send(200, {'alto': a, 'extra': extra, 'stats': stats})


if __name__ == '__main__':
    if not os.environ.get('PRINTAIC_ROOT'): sys.exit('PRINTAIC_ROOT must be set: the data root of the printaic deployment (models/hf, bne/)')
    port = int(os.environ.get('PASS_PORT', '8700')); print('pass_service on', port, flush=True)
    ThreadingHTTPServer(('127.0.0.1', port), H).serve_forever()
