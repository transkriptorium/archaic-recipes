# source: archAIc printed-docs pipeline, runners/bne/vlm_entries.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""30 Nov (Vicent, cell-IoU test): a second opinion on how many index entries START on a Gipuzkoa page -- Qwen3-VL-8B (BNE's vLLM, VLM_URL)
reads the page and lists the order numbers in the first column. book_grid uses the count only to settle weakly evidenced row boundaries.
Answers are cached per page key (VLM_CACHE jsonl), so re-runs never ask twice. counts(images: {key: PIL image or a function returning one}) -> {key: [numbers] or None}."""
import base64, concurrent.futures as cf, io, json, os, re, urllib.request

URL = os.environ.get('VLM_URL', 'http://localhost:8300/v1/chat/completions'); MODEL = os.environ.get('VLM_MODEL', 'Qwen/Qwen3-VL-8B-Instruct')
CACHE = os.environ.get('VLM_CACHE', ''); WORKERS = int(os.environ.get('VLM_WORKERS', '4')); SIDE = int(os.environ.get('VLM_SIDE', '1280'))
PROMPT = ("This is a page of a Spanish notarial index book: a printed table whose first column holds the ORDER NUMBER of each deed "
          "(digits, or a number written in words). Each entry starts on the line where its order number is written. List the order numbers "
          "of the entries that START on this page, top to bottom, as written. Do not list lines at the top that continue an entry from the "
          "previous page (they have no order number), printed headings, or the closing text and signatures. "
          "Answer with JSON only: {\"order_numbers\": [...]}")


def _ask(im):
    im = (im() if callable(im) else im).convert('L'); im.thumbnail((SIDE, SIDE)); b = io.BytesIO(); im.save(b, 'PNG')
    body = dict(model=MODEL, temperature=0, max_tokens=300, messages=[dict(role='user', content=[
        dict(type='image_url', image_url=dict(url='data:image/png;base64,' + base64.b64encode(b.getvalue()).decode())), dict(type='text', text=PROMPT)])])
    r = urllib.request.urlopen(urllib.request.Request(URL, json.dumps(body).encode(), {'Content-Type': 'application/json'}), timeout=600)
    t = json.load(r)['choices'][0]['message']['content']; m = re.search(r'\{.*\}', t, re.S)
    v = json.loads(m.group(0)).get('order_numbers') if m else None
    return [str(x) for x in v] if isinstance(v, list) else None


def counts(images):
    have = {}
    if CACHE and os.path.exists(CACHE):
        for l in open(CACHE):
            try: d = json.loads(l); have[d['key']] = d['numbers']
            except Exception: pass
    todo = [k for k in images if k not in have]
    if todo:
        with cf.ThreadPoolExecutor(WORKERS) as ex:
            futs = {ex.submit(_ask, images[k]): k for k in todo}
            for f in cf.as_completed(futs):
                k = futs[f]
                try: have[k] = f.result()
                except Exception: have[k] = None
                if CACHE:
                    with open(CACHE, 'a') as fo: fo.write(json.dumps(dict(key=k, numbers=have[k])) + '\n')
    return {k: have.get(k) for k in images}
