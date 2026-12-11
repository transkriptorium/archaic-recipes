# source: archAIc printed-docs pipeline, runners/common.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
# edited: private default paths replaced by env
"""Shared helpers for the Printaic print-OCR shootout (stdlib + PIL + numpy only)."""
import sys, json, os, glob, time, threading, subprocess, re
import xml.etree.ElementTree as ET
from PIL import Image, ImageDraw

Image.MAX_IMAGE_PIXELS = None
ROOT = os.environ.get('PRINTAIC_ROOT') or sys.exit('PRINTAIC_ROOT must be set: the data root of the printaic deployment')
OUT = f"{ROOT}/{os.environ.get('OUTDIR', 'out')}"
SETDIR = {'a': 'a', 'b': 'b', 'c': 'c', 'n': 'ne20', 'r': 'round3', 's': 'as20', 'e': 'layout_eval', 'p': 'pastreader'}


def list_pages(sets='abc'):
    out = []
    for s in sets:
        for p in sorted(glob.glob(f'{ROOT}/pages/{SETDIR[s]}/*')):
            if p.endswith(('.jpg', '.png')) and '.overlay.' not in p:
                out.append((s, os.path.splitext(os.path.basename(p))[0], p))
    return out


def page_filter():
    """PAGES env var: comma list of page ids or set letters; default all."""
    sel = os.environ.get('PAGES')
    pages = list_pages(os.environ.get('SETS', 'abc'))
    if not sel:
        return pages
    keys = sel.split(',')
    return [p for p in pages if p[0] in keys or p[1] in keys]


def _pids_tree(root):
    pids = {root}
    try:
        out = subprocess.run(['ps', '-e', '-o', 'pid=,ppid='], capture_output=True, text=True).stdout
        kids = {}
        for l in out.split():
            pass
        rows = [r.split() for r in out.strip().splitlines()]
        changed = True
        while changed:
            changed = False
            for pid, ppid in rows:
                if int(ppid) in pids and int(pid) not in pids:
                    pids.add(int(pid)); changed = True
    except Exception:
        pass
    return pids


class GpuPeak:
    """Samples nvidia-smi per-process memory for this process tree (or extra pids)."""
    def __init__(self, interval=0.15, extra_pids=()):
        self.interval = interval; self.extra = set(extra_pids)
        self.peak = 0; self._run = False; self._t = None

    def _sample(self):
        try:
            out = subprocess.run(['nvidia-smi', '--query-compute-apps=pid,used_memory', '--format=csv,noheader,nounits'],
                                 capture_output=True, text=True, timeout=5).stdout
        except Exception:
            return 0
        pids = _pids_tree(os.getpid()) | self.extra
        tot = 0
        for l in out.strip().splitlines():
            try:
                pid, mem = [x.strip() for x in l.split(',')]
                if int(pid) in pids:
                    tot += int(mem)
            except Exception:
                pass
        return tot

    def _loop(self):
        while self._run:
            self.peak = max(self.peak, self._sample()); time.sleep(self.interval)

    def start(self):
        self.peak = self._sample(); self._run = True
        self._t = threading.Thread(target=self._loop, daemon=True); self._t.start(); return self

    def stop(self):
        self._run = False
        if self._t: self._t.join()
        self.peak = max(self.peak, self._sample()); return self.peak


def free_gpu_mb():
    out = subprocess.run(['nvidia-smi', '--query-gpu=memory.used,memory.total', '--format=csv,noheader,nounits'],
                         capture_output=True, text=True).stdout.split(',')
    return int(out[1]) - int(out[0])


def bbox_of(poly):
    xs = [p[0] for p in poly]; ys = [p[1] for p in poly]
    return [min(xs), min(ys), max(xs), max(ys)]


def rect_poly(b):
    x0, y0, x1, y1 = b
    return [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]


def _r(v):
    return round(float(v), 1)


def write_result(engine, page_id, image_path, seconds, gpu_mem_mb, lines, words, word_boxes, notes='', sett=None):
    """lines: [{polygon, baseline, text, conf}], words: [{bbox, text, conf, line_idx}]"""
    im = Image.open(image_path); W, H = im.size
    for l in lines:
        l['polygon'] = [[_r(x), _r(y)] for x, y in l['polygon']]
        if l.get('baseline'):
            l['baseline'] = [[_r(x), _r(y)] for x, y in l['baseline']]
        else:
            l['baseline'] = None
        l.setdefault('text', ''); l.setdefault('conf', None)
    for w in words:
        w['bbox'] = [_r(v) for v in w['bbox']]; w.setdefault('conf', None); w.setdefault('line_idx', None)
    res = dict(engine=engine, page_id=page_id, image_w=W, image_h=H, seconds=round(seconds, 3),
               gpu_mem_mb=gpu_mem_mb, lines=lines, words=words, word_boxes=word_boxes, notes=notes)
    d = f'{OUT}/{engine}'; os.makedirs(d, exist_ok=True)
    json.dump(res, open(f'{d}/{page_id}.json', 'w'), ensure_ascii=False)
    sett = sett or page_id[0]
    if sett in 'bc' and not os.environ.get('NO_OVERLAY'):
        overlay(image_path, res, f'{d}/{page_id}.overlay.png')
    return res


def overlay(image_path, res, out_path, max_side=3000):
    im = Image.open(image_path).convert('RGB'); W, H = im.size
    s = min(1.0, max_side / max(W, H))
    if s < 1: im = im.resize((int(W * s), int(H * s)))
    d = ImageDraw.Draw(im)
    lw = max(1, int(3 * s + 0.5))
    for l in res['lines']:
        pts = [(x * s, y * s) for x, y in l['polygon']]
        if len(pts) >= 2: d.line(pts + [pts[0]], fill=(0, 80, 255), width=lw + 1)
    for w in res['words']:
        x0, y0, x1, y1 = [v * s for v in w['bbox']]
        d.rectangle([x0, y0, max(x0, x1), max(y0, y1)], outline=(230, 0, 0), width=lw)
    im.save(out_path)


def parse_alto(path, img_w=None):
    """Generic ALTO v2-4 parser -> lines, words in pixel coords. Handles inch1200/mm10 by scaling to img_w."""
    tree = ET.parse(path); root = tree.getroot()
    ns = re.match(r'\{.*\}', root.tag); ns = ns.group(0) if ns else ''
    q = lambda t: ns + t
    unit = root.find(f'.//{q("MeasurementUnit")}')
    unit = unit.text.strip() if unit is not None and unit.text else 'pixel'
    page = root.find(f'.//{q("Page")}')
    scale = 1.0
    if unit != 'pixel' and img_w and page is not None and page.get('WIDTH'):
        scale = img_w / float(page.get('WIDTH'))
    f = lambda v: float(v) * scale
    lines, words = [], []
    for tl in root.iter(q('TextLine')):
        poly = None
        sh = tl.find(f'{q("Shape")}/{q("Polygon")}')
        if sh is not None and sh.get('POINTS'):
            nums = [float(v) for v in re.split(r'[ ,]+', sh.get('POINTS').strip())]
            poly = [[nums[i] * scale, nums[i + 1] * scale] for i in range(0, len(nums) - 1, 2)]
        if poly is None:
            x, y, w, h = f(tl.get('HPOS')), f(tl.get('VPOS')), f(tl.get('WIDTH')), f(tl.get('HEIGHT'))
            poly = rect_poly([x, y, x + w, y + h])
        base = None
        bl = tl.get('BASELINE')
        if bl and re.search(r'[ ,]', bl.strip()):
            nums = [float(v) for v in re.split(r'[ ,]+', bl.strip())]
            base = [[nums[i] * scale, nums[i + 1] * scale] for i in range(0, len(nums) - 1, 2)]
        li = len(lines); toks = []; confs = []
        for s in tl.iter(q('String')):
            x, y, w, h = f(s.get('HPOS', 0)), f(s.get('VPOS', 0)), f(s.get('WIDTH', 0)), f(s.get('HEIGHT', 0))
            c = s.get('WC'); c = float(c) if c not in (None, '') else None
            words.append(dict(bbox=[x, y, x + w, y + h], text=s.get('CONTENT', ''), conf=c, line_idx=li))
            toks.append(s.get('CONTENT', '')); confs.append(c)
        cs = [c for c in confs if c is not None]
        lines.append(dict(polygon=poly, baseline=base, text=' '.join(toks), conf=(sum(cs) / len(cs)) if cs else None))
    return lines, words, unit, scale


class Timer:
    def __enter__(self):
        self.t0 = time.time(); return self

    def __exit__(self, *a):
        self.s = time.time() - self.t0
