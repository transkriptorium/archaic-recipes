import glob, io, json, os, shutil, sys, threading, urllib.error, urllib.request
from http.server import ThreadingHTTPServer

import pytest
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import pass_service as PS  # noqa: E402

FIX = os.path.join(HERE, '..', '..', 'fixtures', 'bne')
KEY = 'agricultura_y_ganaderia__edfd1058-9bd5-4585-8359-5f88d11d24ee__p0001'


@pytest.fixture(scope='module')
def url():
    for v in ('VLLM_URL', 'TATR_URL', 'LAYOUT_URL'): os.environ.pop(v, None)   # tier 1 only; no service is up here
    srv = ThreadingHTTPServer(('127.0.0.1', 0), PS.H); threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield f'http://127.0.0.1:{srv.server_port}'
    srv.shutdown()


def post(url, name, alto='<a/>', image=b'x', params='{}'):
    b = '----t'; body = b''
    for n, v in (('alto', alto.encode()), ('image', image), ('params', params.encode())):
        body += f'--{b}\r\nContent-Disposition: form-data; name="{n}"\r\n\r\n'.encode() + v + b'\r\n'
    body += f'--{b}--\r\n'.encode()
    req = urllib.request.Request(f'{url}/pass/{name}', data=body, headers={'Content-Type': f'multipart/form-data; boundary={b}'})
    try:
        r = urllib.request.urlopen(req); return r.status, json.load(r)
    except urllib.error.HTTPError as e:
        return e.code, json.load(e)


def test_health_lists_passes(url):
    r = json.load(urllib.request.urlopen(url + '/health'))
    assert r['ok'] and set(r['passes']) == {'layout_fix', 'read_lines', 'watermark', 'abbr', 'tables', 'describe'}


def test_unknown_pass(url):
    assert post(url, 'nope') == (404, {'error': 'unknown_pass'})


@pytest.mark.parametrize('name', ['read_lines', 'abbr', 'tables', 'describe'])
def test_service_pass_unset_is_503(url, name):
    assert post(url, name) == (503, {'error': 'service_unavailable', 'pass': name})


def test_layout_fix_matches_direct_call(url, tmp_path):
    alto = open(f'{FIX}/oracle/{KEY}.merged.alto.xml', encoding='utf-8').read(); img = open(f'{FIX}/pages/{KEY}.jpg', 'rb').read()
    p = tmp_path / 'p.alto.xml'; p.write_text(alto, encoding='utf-8')
    stats, halves = PS.LF.fix_page_file(str(p), Image.open(io.BytesIO(img)).convert('RGB'), layout=None, P=PS.LF.params())
    code, r = post(url, 'layout_fix', alto, img)
    assert code == 200 and r['alto'] == p.read_text(encoding='utf-8') and r['stats'] == stats and r['extra'] == {'halves': halves}


def test_read_lines_returns_pero_fallback_ids_and_uses_the_pero_part(url, monkeypatch):
    monkeypatch.setenv('VLLM_URL', 'http://x')
    seen = {}
    def fake(script, args, env_extra, params):
        od = args[0]; seen['raw'] = json.load(open(args[args.index('--pero-raw-dir') + 1] + f"/{params['key']}.pero_raw.json"))
        open(f'{od}/pero_lines.jsonl', 'w').write('\n'.join(json.dumps(r) for r in (dict(line_id='a', source='qwen'), dict(line_id='b', source='pero'))))
    monkeypatch.setattr(PS, '_sub', fake)
    b = '----t'; body = b''
    for n, v in (('alto', b'<a/>'), ('image', b'x'), ('pero', json.dumps({'raw': {'a': 'A'}}).encode())):
        body += f'--{b}\r\nContent-Disposition: form-data; name="{n}"\r\n\r\n'.encode() + v + b'\r\n'
    body += f'--{b}--\r\n'.encode()
    req = urllib.request.Request(f'{url}/pass/read_lines', data=body, headers={'X-Page-Id': 'th__u__p0001', 'Content-Type': f'multipart/form-data; boundary={b}'})
    r = json.load(urllib.request.urlopen(req))
    assert r['extra'] == {'pero_fallback_ids': ['b']} and seen['raw'] == {'a': 'A'}


def test_page_key_is_sanitised_for_use_as_a_file_name(url, monkeypatch):
    seen = []
    monkeypatch.setattr(PS, 'run_pass', lambda name, alto, image, params: (seen.append(params['key']), (alto, {}, {}))[1])
    assert post(url, 'watermark', params='{"key": "a/b c.d-e_1"}')[0] == 200
    assert seen == ['a_b_c.d-e_1']
    assert post(url, 'watermark', params='{"key": "../x"}')[0] == 400 and len(seen) == 1


def test_null_params_are_empty_params(url):
    alto = open(f'{FIX}/oracle/{KEY}.merged.alto.xml', encoding='utf-8').read()
    assert post(url, 'watermark', alto, params='null')[0] == 200


def test_chunked_request_body(url):
    import http.client
    b = '----t'; body = b''
    alto = open(f'{FIX}/oracle/{KEY}.merged.alto.xml', encoding='utf-8').read()
    for n, v in (('alto', alto.encode()), ('image', b'x'), ('params', b'{}')):
        body += f'--{b}\r\nContent-Disposition: form-data; name="{n}"\r\n\r\n'.encode() + v + b'\r\n'
    body += f'--{b}--\r\n'.encode()
    c = http.client.HTTPConnection(url[len('http://'):])
    c.request('POST', '/pass/watermark', body=iter([body[:30], body[30:]]), headers={'Content-Type': f'multipart/form-data; boundary={b}', 'Transfer-Encoding': 'chunked'}, encode_chunked=True)
    r = c.getresponse(); assert r.status == 200 and json.load(r)['stats']['pages'] == 1


def test_watermark_runs(url):
    alto = open(f'{FIX}/oracle/{KEY}.merged.alto.xml', encoding='utf-8').read()
    code, r = post(url, 'watermark', alto, b'x')
    assert code == 200 and r['stats']['pages'] == 1


def test_third_concurrent_request_waits(url, monkeypatch):
    monkeypatch.setenv('PASS_CONCURRENCY', '2'); PS._SEMS.clear()
    lock = threading.Lock(); gate = threading.Event(); st = {'now': 0, 'max': 0}
    def slow(name, alto, image, params):
        with lock: st['now'] += 1; st['max'] = max(st['max'], st['now'])
        gate.wait(5)
        with lock: st['now'] -= 1
        return alto, {}, {}
    monkeypatch.setattr(PS, 'run_pass', slow)
    ts = [threading.Thread(target=post, args=(url, 'watermark')) for _ in range(3)]
    for t in ts: t.start()
    import time; time.sleep(0.5)
    assert st['now'] == 2   # the third is parked on the semaphore
    gate.set()
    for t in ts: t.join()
    assert st['max'] == 2


SVC = os.path.join(HERE, '..')


def test_supervise_and_stack_files():
    import subprocess
    sup = f'{SVC}/models/supervise.sh'
    assert subprocess.run(['bash', '-n', sup]).returncode == 0
    text = open(sup).read()
    for f in ('layout_service.py', 'tatr_service.py', 'pero_service.py'):
        assert os.path.exists(f'{SVC}/models/bne/services/{f}') and f'$D/{f}' in text
    for f in ('alto_poly.py', 'bne/pero_state.py', 'bne/img_safe.py'):
        assert os.path.exists(f'{SVC}/models/{f}')
    r = subprocess.run(['bash', sup], env={'PATH': os.environ['PATH'], 'SERVICES_DIR': '/x'}, capture_output=True, text=True)
    assert r.returncode != 0 and 'R: the printaic data root' in r.stderr   # no private default


def test_no_private_default_paths():
    import subprocess
    root = os.path.dirname(os.path.realpath(SVC))
    assert os.path.isdir(f'{root}/oracle')
    files = subprocess.run(['git', 'ls-files', 'services', 'oracle', 'recipes', 'crates', 'docs'], cwd=root, capture_output=True, text=True, check=True).stdout.split()
    hits = []
    for f in files:
        if f.endswith(('uv.lock', 'test_pass_service.py')) or not os.path.isfile(f'{root}/{f}'): continue
        try: text = open(f'{root}/{f}', encoding='utf-8').read()
        except UnicodeDecodeError: continue   # binary
        if '/DATA/' in text or '/home/' in text: hits.append(f)
    assert hits == []


def test_env_endpoint_is_an_allowlist(url, monkeypatch):
    for k, v in (('DB_AUTH', 'x'), ('APP_PASSWD', 'x'), ('SENTRY_DSN', 'x'), ('PATH_TO_CREDENTIALS', 'x'), ('LINE_PROMPT', 'json_pure'), ('BG_X', '1')): monkeypatch.setenv(k, v)
    got = json.load(urllib.request.urlopen(url + '/_env'))
    assert got['LINE_PROMPT'] == 'json_pure' and got['BG_X'] == '1'
    assert not {'DB_AUTH', 'APP_PASSWD', 'SENTRY_DSN', 'PATH_TO_CREDENTIALS', 'PATH', 'HOME'} & set(got)
