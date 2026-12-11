#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow"]
# ///
"""Recording proxy in front of vLLM. The Python passes talk to it as if it were the model server; it forwards /v1/chat/completions
and keeps {request: normalised, response: verbatim} per call.
  POST /_scope {"pid", "pass"}   start a new list for that page and pass
  POST /_flush                   write <out>/<pid>.<pass>.model_calls.json and clear the list
Normalisation (the Rust testkit does the same): each image_url part's `image_url` becomes {w, h, rgb_sha256 of the RGB bytes,
thumb: 256 u8, the 16x16 box mean of the gray image}. Everything else is untouched.
  uv run oracle/record_proxy.py --vllm http://127.0.0.1:8300 --listen 127.0.0.1:8310 --out fixtures/bne/recorded"""
import argparse, base64, hashlib, io, json, os, threading, urllib.request, urllib.error
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from PIL import Image

PREFIX = 'data:image/png;base64,'


def thumb(im):
    """16x16 box mean of the gray image; cell i spans floor(i*n/16)..max(start+1, floor((i+1)*n/16)); mean rounded half up."""
    g = im.convert('L'); w, h = g.size; out = []
    for j in range(16):
        y0 = j * h // 16; y1 = max(y0 + 1, (j + 1) * h // 16)
        for i in range(16):
            x0 = i * w // 16; x1 = max(x0 + 1, (i + 1) * w // 16)
            n = (x1 - x0) * (y1 - y0)
            s = sum(v * c for v, c in enumerate(g.crop((x0, y0, x1, y1)).histogram()))
            out.append((2 * s + n) // (2 * n))
    return out


def normalise_image(url, keep=None):
    if not url.startswith(PREFIX):
        raise ValueError('image url is not a base64 PNG data URL')
    raw = base64.b64decode(url[len(PREFIX):]); im = Image.open(io.BytesIO(raw)).convert('RGB')
    d = dict(w=im.width, h=im.height, rgb_sha256=hashlib.sha256(im.tobytes()).hexdigest(), thumb=thumb(im))
    if keep:
        open(os.path.join(keep, d['rgb_sha256'][:16] + '.png'), 'wb').write(raw)
    return d


def normalise_request(body, keep=None):
    body = json.loads(json.dumps(body))
    for m in body.get('messages', []):
        if isinstance(m.get('content'), list):
            for p in m['content']:
                if p.get('type') == 'image_url':
                    p['image_url'] = normalise_image(p['image_url']['url'], keep)
    return body


class Proxy:
    def __init__(self, vllm, out, keep=None):
        self.vllm, self.out, self.keep = vllm.rstrip('/'), out, keep
        self.scope, self.calls, self.lock = None, [], threading.Lock()
        os.makedirs(out, exist_ok=True)
        if keep:
            os.makedirs(keep, exist_ok=True)

    def set_scope(self, pid, name):
        with self.lock:
            self.scope, self.calls = (pid, name), []

    def flush(self):
        with self.lock:
            if self.scope is None:
                raise RuntimeError('flush before scope')
            path = os.path.join(self.out, f'{self.scope[0]}.{self.scope[1]}.model_calls.json')
            json.dump(self.calls, open(path, 'w'), ensure_ascii=False); n = len(self.calls); self.calls = []
            return path, n

    def forward(self, raw):
        req = urllib.request.Request(self.vllm + '/v1/chat/completions', data=raw, headers={'Content-Type': 'application/json'})
        try:
            with urllib.request.urlopen(req, timeout=900) as r:
                resp = r.read()
            call = dict(request=normalise_request(json.loads(raw), self.keep), response=json.loads(resp))
            with self.lock:
                self.calls.append(call)
            return 200, resp
        except urllib.error.HTTPError as e:   # the client retries; a failed call is not recorded
            return e.code, e.read()


def make_server(listen, proxy):
    class H(BaseHTTPRequestHandler):
        def _send(self, code, body):
            self.send_response(code); self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body))); self.end_headers(); self.wfile.write(body)

        def do_POST(self):
            raw = self.rfile.read(int(self.headers.get('Content-Length') or 0))
            try:
                if self.path == '/v1/chat/completions':
                    return self._send(*proxy.forward(raw))
                if self.path == '/_scope':
                    d = json.loads(raw); proxy.set_scope(d['pid'], d['pass']); return self._send(200, b'{}')
                if self.path == '/_flush':
                    p, n = proxy.flush(); return self._send(200, json.dumps(dict(path=p, calls=n)).encode())
            except Exception as e:
                return self._send(500, json.dumps(dict(error=repr(e))).encode())
            self._send(404, b'{"error":"not_found"}')

        def log_message(self, *a):
            pass
    host, port = listen.rsplit(':', 1)
    return ThreadingHTTPServer((host, int(port)), H)


if __name__ == '__main__':
    ap = argparse.ArgumentParser()
    ap.add_argument('--vllm', default='http://127.0.0.1:8300'); ap.add_argument('--listen', default='127.0.0.1:8310')
    ap.add_argument('--out', default='fixtures/bne/recorded'); ap.add_argument('--keep-images', help='also write each request PNG here, for debugging mismatches')
    a = ap.parse_args()
    make_server(a.listen, Proxy(a.vllm, a.out, a.keep_images)).serve_forever()
