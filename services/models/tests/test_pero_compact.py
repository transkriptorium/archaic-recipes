"""CPU tests for the PERO v2 reply. They use pero_ocr's own PageLayout/TextLine with synthetic logits (no torch, no GPU):
PYTHONPATH=<pero-ocr checkout> pytest services/models/tests   (skipped when pero_ocr cannot be imported)."""
import builtins, json, os, re, sys, tempfile
import numpy as np, pytest
from lxml import etree as ET
from scipy import sparse

HERE = os.path.dirname(os.path.abspath(__file__)); MODELS = os.path.dirname(HERE)
sys.path[:0] = [MODELS, os.path.join(MODELS, 'pipeline')]
pytest.importorskip('pero_ocr.core.layout')
from pero_ocr.core.crop_engine import EngineLineCropper
from pero_ocr.core.force_alignment import align_text
from pero_ocr.core.layout import PageLayout, RegionLayout, TextLine
import pero_compact as pc
from alto_poly import _clamp_box

W, H = 1000, 500
CHARS = list('abcd ') + ['​']   # blank last, as PytorchEngineLineOCR


def make_line(lid, text, x0=100, x1=700, y=200, bend=0.0003, peak=5.0, zero_floor=False):
    xs = np.linspace(x0, x1, 7); base = np.stack([xs, y + bend * (xs - (x0 + x1) / 2) ** 2], 1)
    lab = [CHARS.index(c) for c in text]; frames = []
    for c in lab: frames += [c, c, len(CHARS) - 1]
    d = np.zeros((len(frames), len(CHARS))) if zero_floor else np.full((len(frames), len(CHARS)), -5.0)
    d[np.arange(len(frames)), frames] = 80 if zero_floor else peak
    poly = np.array([[x0, y - 20], [x1, y - 20], [x1, y + 10], [x0, y + 10]], float)
    return TextLine(id=lid, baseline=base, polygon=poly, heights=np.array([20, 8]), transcription=text, logits=sparse.csc_matrix(d),
                    characters=CHARS, logit_coords=[0, len(frames)])


def page(*lines):
    pl = PageLayout(id='p', page_size=(H, W)); r = RegionLayout('r1', np.array([[90, 150], [710, 150], [710, 400], [90, 400]], float)); r.lines = list(lines)
    pl.regions = [r]; return pl


def alto_strings(pl):
    root = ET.fromstring(pl.to_altoxml_string().encode()); ns = {'a': root.tag[1:].split('}')[0]}
    return [(s.get('CONTENT'), int(s.get('HPOS')), int(s.get('VPOS')), int(s.get('WIDTH')), int(s.get('HEIGHT')), s.get('WC')) for s in root.iterfind('.//a:String', ns)], \
           [(int(s.get('HPOS')), int(s.get('VPOS'))) for s in root.iterfind('.//a:SP', ns)]


def compact(pl, **kw):
    return pc.compact_page(pl, 'p', W, H, 'JPEG', False, pc.engine_info('m'), **kw)


def test_clamp_matches_add_polygons():
    rng = np.random.default_rng(0)
    boxes = np.concatenate([rng.integers(-300, 1300, (500, 4)), [[-5, -5, 3, 3], [999, 499, 10, 10], [1000, 500, 0, 0], [-10, 0, 4, 0], [0, 0, 1000, 500]]])
    got = pc.clamp_boxes(boxes, W, H)
    for b, g in zip(boxes, got):
        el = ET.Element('e', HPOS=str(b[0]), VPOS=str(b[1]), WIDTH=str(b[2]), HEIGHT=str(b[3])); _clamp_box(el, W, H)
        assert [int(el.get(k)) for k in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')] == g.tolist(), b


def test_words_equal_to_altoxml():
    pl = page(make_line('l1', 'ab cd', peak=3.0), make_line('l2', 'dd a', y=300, bend=-0.0002, peak=2.0))
    strings, sps = alto_strings(pl)
    out = compact(page(make_line('l1', 'ab cd', peak=3.0), make_line('l2', 'dd a', y=300, bend=-0.0002, peak=2.0)))
    words = [w for r in out['regions'] for l in r['lines'] for w in l['words']]
    assert [(w['text'], w['x'], w['y'], w['w'], w['h']) for w in words] == [s[:5] for s in strings]
    assert [str(w['wc']) for w in words] == [s[5] for s in strings]
    # the SP after a word starts at x_end (or x + w), with the previous word's y
    sp_out = [(w.get('x_end', w['x'] + w['w']), w['y']) for r in out['regions'] for l in r['lines'] for w in l['words'][:-1]]
    assert sp_out == sps
    l = out['regions'][0]['lines'][0]
    assert len(l['char_conf']) == len('ab cd') and [len(w['chars']) for w in l['words']] == [2, 2]


def test_wc_integral_serialises_as_integer():
    out = compact(page(make_line('l1', 'ab cd', zero_floor=True)))
    wcs = [w['wc'] for w in out['regions'][0]['lines'][0]['words']]
    assert wcs == [1, 1] and all(type(w) is int for w in wcs) and '"wc":1,' in json.dumps(out, separators=(',', ':'))
    assert [s[5] for s in alto_strings(page(make_line('l1', 'ab cd', zero_floor=True)))[0]] == ['1', '1']
    out = compact(page(make_line('l1', 'ab cd', peak=3.0)))
    assert all(isinstance(w['wc'], float) for w in out['regions'][0]['lines'][0]['words'])


def test_ids_and_text_filter():
    blank = make_line('b', 'ab'); blank.transcription = '  '
    none = make_line('n', 'ab'); none.transcription = None
    out = compact(page(make_line('a', 'ab'), blank, none, make_line('c', 'cd')), detail='lines')
    r = out['regions'][0]; assert r['id'] == 'block_r1'
    assert [l['id'] for l in r['lines']] == ['a', 'b', 'n', 'c'] and [l['order'] for l in r['lines']] == [0, 1, 2, 3]
    assert [l['id'] for l in r['lines'] if l['text'].strip()] == ['a', 'c']
    assert 'words' not in r['lines'][1] and r['lines'][2]['text'] == ''
    assert 'chars' not in r['lines'][0]['words'][0] and 'char_conf' not in r['lines'][0]
    assert r['lines'][0]['baseline'][0][1] == int(np.average(make_line('a', 'ab').baseline[:, 1]))
    ps = alto_ps(page(make_line('a', 'ab')))
    assert compact(page(make_line('a', 'ab')))['print_space'] == ps


def alto_ps(pl):
    root = ET.fromstring(pl.to_altoxml_string().encode()); e = next(root.iter('{*}PrintSpace'))
    return dict(x=int(e.get('HPOS')), y=int(e.get('VPOS')), w=int(e.get('WIDTH')), h=int(e.get('HEIGHT')))


def test_no_file_is_created(monkeypatch):
    real = builtins.open

    def guard(f, mode='r', *a, **k):
        assert not set(mode) & set('wax+'), f'write open of {f}'
        return real(f, mode, *a, **k)
    monkeypatch.setattr(builtins, 'open', guard); monkeypatch.setattr(tempfile, 'tempdir', '/nonexistent/none')
    out = compact(page(make_line('a', 'ab cd')))
    assert out['regions'][0]['lines'][0]['words']


def test_frame_xy_follows_the_cropper_and_the_alto_word_boxes():
    crop = EngineLineCropper(line_height=32, poly=2, scale=1)
    line = make_line('a', 'ab cd', x0=100, x1=700, bend=0.0006)
    coords = crop.get_crop_inputs(line.baseline, line.heights, 32); Wc = coords.shape[1]; T = (32 + Wc) // 4 - 8
    fx, fy = pc.frame_xy(coords, line.heights, T, W, H)
    assert len(fx) == len(fy) == T and all(a <= b for a, b in zip(fx, fx[1:])) and fx[0] >= 100 - 5 and fx[-1] <= 700 + 5
    fit = np.poly1d(np.polyfit(line.baseline[:, 0], line.baseline[:, 1], 2))   # the baseline the cropper samples is this quadratic
    assert max(abs(np.array(fy) - fit(np.array(fx)))) <= 1.5
    assert max(abs(fy[i] - fy[0]) for i in range(T)) > 10   # the curve is really curved
    # against what to_altoxml places: with this line's own logits sliced to T frames, each word's box spans its aligned frames
    lp = line.get_full_logprobs(); label = np.array([CHARS.index(c) for c in line.transcription])
    aligned = align_text(-lp, label, len(CHARS) - 1)
    strings, _ = alto_strings(page(line))
    for (w, hpos, _, wid, _, _), (a, b) in zip(strings, [(aligned[0], aligned[1]), (aligned[3], aligned[4])]):
        # frame-centre positions of the word's first and last character, scaled from the logits' own frame count onto the T-frame map
        f0, f1 = int(a * T / lp.shape[0]), min(T - 1, int(b * T / lp.shape[0]))
        assert hpos - 8 <= fx[f0] and fx[f1] <= hpos + wid + 8, (w, hpos, wid, fx[f0], fx[f1])


def test_matrix_shape_blank_kept_and_unavailable():
    lp = np.log(np.array([[.5, .3, .1, .06, .04], [.01, .02, .03, .04, .9]]))   # K = 5, blank = 4
    idx, q, k = pc.top_k(lp, 2)
    i = np.frombuffer(idx, '<u2').reshape(2, k); qq = np.frombuffer(q, np.uint8).reshape(2, k)
    assert i.tolist() == [[0, 4], [4, 3]]   # frame 0: blank replaces the 2nd best
    assert abs(np.exp(-int(qq[0, 0]) / 16) - .5) < .04 and qq.max() <= 255
    out = pc.compact_page(page(make_line('a', 'ab')), 'p', W, H, 'JPEG', False, pc.engine_info('m'), dense=None, unavailable='model_type transformer')
    assert out['logits_unavailable'] == 'model_type transformer' and 'alphabet' not in out


def test_binary_body_locates_each_line_matrix():
    import struct
    blob = bytearray(); line = make_line('a', 'ab cd'); raw = np.random.default_rng(1).normal(size=(10, len(CHARS))).astype(np.float32)
    crop = EngineLineCropper(line_height=32, poly=2, scale=1); Wc = crop.get_crop_inputs(line.baseline, line.heights, 32).shape[1]
    T = (32 + Wc) // 4 - 8; raw = np.random.default_rng(1).normal(size=(T, len(CHARS)))
    m = pc._matrix(line, (raw, T), crop, 3, W, H, blob)   # the slice and its tight frame count, as tap_slice gives them
    assert m['frames'] == T and m['k'] == 3 and m['off'] == 0 and m['len'] == 3 * T * 3 == len(blob)
    body = pc.binary_body({'version': 2}, blob); n = struct.unpack('<I', body[:4])[0]
    assert json.loads(body[4:4 + n]) == {'version': 2} and body[4 + n:] == bytes(blob)
    assert np.frombuffer(bytes(blob[:2 * T * 3]), '<u2').max() < len(CHARS)


def test_x_end_is_clamped_like_the_sp_hpos_at_the_right_edge():
    mk = lambda: page(make_line('a', 'ab cd', x0=700, x1=1100, peak=3.0))   # the line runs past the right edge
    root = ET.fromstring(mk().to_altoxml_string().encode())
    sps = [s for s in root.iter('{*}SP')]
    for sp in sps: _clamp_box(sp, W, H)
    out = compact(mk())
    ws = out['regions'][0]['lines'][0]['words']
    assert [(w.get('x_end', w['x'] + w['w']), w['y']) for w in ws[:-1]] == [(int(sp.get('HPOS')), int(sp.get('VPOS'))) for sp in sps]
    assert all(w.get('x_end', 0) <= W - 1 for w in ws)


class FakeEngine:
    characters = CHARS

    def __init__(self, T): self.T = T

    def process_lines(self, lines, sparse_logits=True, tight_crop_logits=False, no_logits=False):
        rng = np.random.default_rng(3); lg = [rng.normal(size=(self.T + 40, len(CHARS))).astype(np.float32) for _ in lines]
        co = [[8, 8 + self.T] for _ in lines]
        if sparse_logits:
            from pero_ocr.ocr_engine.softmax import softmax
            for i, l in enumerate(lg): l[softmax(l, axis=1) < 0.0001] = 0; lg[i] = sparse.csc_matrix(l)
        return ['x'] * len(lines), lg, co


class FakePP:
    def __init__(self, drop=0, cropper=True, ctc=True):
        self.crop = EngineLineCropper(line_height=32, poly=2, scale=1); self.drop = drop; self.line_cropper = type('C', (), {'crop_engine': self.crop})() if cropper else None
        T = (32 + self.crop.get_crop_inputs(make_line('a', 'ab').baseline, make_line('a', 'ab').heights, 32).shape[1]) // 4 - 8
        self.ocr = type('O', (), {'ocr_engine': FakeEngine(T), 'provides_ctc_logits': ctc})()

    def process_page(self, img, pl):
        lines = [make_line('a', 'ab cd'), make_line('b', 'dd a', y=300)]
        r = RegionLayout('r1', np.array([[90, 150], [710, 150], [710, 400], [90, 400]], float)); r.lines = lines; pl.regions = [r]
        _, lg, co = self.ocr.ocr_engine.process_lines([None] * (len(lines) - self.drop))
        for l, g, c in zip(lines, lg, co): l.logits, l.logit_coords = g, c
        return pl


def v2(pp, **kw): return pc.run_v2(pp, None, 'p', W, H, 'JPEG', False, 'm', **kw)


def test_handler_work_with_matching_slices_sends_the_matrix_and_restores_the_engine():
    pp = FakePP(); body, blob = v2(pp, want=True)
    assert 'logits_unavailable' not in body and len(body['alphabet']) == len(CHARS) and blob
    ls = [l for r in body['regions'] for l in r['lines']]
    assert all('logits' in l for l in ls) and sum(l['logits']['len'] for l in ls) == len(blob)
    assert 'process_lines' not in vars(pp.ocr.ocr_engine)   # the tap is removed
    body, blob = v2(pp, want=False); assert blob is None and 'alphabet' not in body and all('logits' not in l for r in body['regions'] for l in r['lines'])


def test_slice_count_mismatch_is_explicit_not_an_empty_matrix():
    body, blob = v2(FakePP(drop=1), want=True)
    assert body['logits_unavailable'] == 'line/slice count mismatch' and blob is None and 'alphabet' not in body
    assert all('logits' not in l for r in body['regions'] for l in r['lines']) and body['regions'][0]['lines'][0]['words']


def test_no_line_cropper_and_transformer_are_explicit():
    assert v2(FakePP(cropper=False), want=True)[0]['logits_unavailable'] == 'no line cropper'
    assert v2(FakePP(ctc=False), want=True)[0]['logits_unavailable'] == 'model_type transformer'


def test_a_final_mark_in_the_right_padding_is_in_the_slice():
    CHARS = list('ab. ') + ['\u200b']; BLANK = len(CHARS) - 1

    def greedy(cls):
        out, prev = [], None
        for c in cls:
            if c != prev and c != BLANK: out.append(CHARS[c])
            prev = c
        return ''.join(out)

    crop = EngineLineCropper(line_height=32, poly=2, scale=1)
    xs = np.linspace(100, 400, 5); base = np.stack([xs, np.full(5, 200.0)], 1)
    poly = np.array([[100, 180], [400, 180], [400, 210], [100, 210]], float)
    line = TextLine(id='l', baseline=base, polygon=poly, heights=np.array([20, 8]), transcription='ab ab.', characters=CHARS)
    t0 = (32 + crop.get_crop_inputs(line.baseline, line.heights, 32).shape[1]) // 4 - 8   # the tight frames the cropper map covers
    co = [8, 8 + t0]
    # the padded row: 8 padding frames, the line, then 8 + 4 more; PERO reads "ab ab" in the line and the "." 3 frames past co[1]
    frames = [BLANK] * (co[1] + 12)
    for i, c in enumerate('ab ab'): frames[8 + 2 + 3 * i] = CHARS.index(c)
    frames[co[1] + 2] = CHARS.index('.')
    frames[co[1] + 10] = CHARS.index('a')   # past the line's own padding: another line's width in the batch, never read
    row = np.full((len(frames), len(CHARS)), -5.0); row[np.arange(len(frames)), frames] = 5.0
    assert greedy(row[co[0]:co[1]].argmax(1)) == 'ab ab'   # the bug: the tight slice loses the final mark
    assert pc.slice_end(row, co) == co[1] + 3
    line.logits, line.logit_coords = sparse.csc_matrix(row[:co[1] + 8]), co
    pl = PageLayout(id='p', page_size=(H, W)); r = RegionLayout('r1', np.array([[90, 150], [710, 150], [710, 400], [90, 400]], float))
    r.lines = [line]; pl.regions = [r]
    blob = bytearray()
    out = pc.compact_page(pl, 'p', W, H, 'JPEG', False, pc.engine_info('m'), dense={'l': pc.tap_slice(row, co)}, crop_engine=crop, k=3,
                          alphabet=CHARS, blob=blob)
    lg = out['regions'][0]['lines'][0]['logits']; T, k = lg['frames'], lg['k']
    idx = np.frombuffer(bytes(blob[lg['off']:lg['off'] + 2 * T * k]), '<u2').reshape(T, k)
    assert T == t0 + 3 and greedy(idx[:, 0]) == line.transcription
    # the extra frames continue the baseline at the frame spacing
    fx = lg['fx']; assert len(fx) == len(lg['fy']) == T and abs((fx[-1] - fx[-2]) - (fx[t0 - 1] - fx[t0 - 2])) <= 1 and fx[-1] > fx[t0 - 1]
    # the words align with the mark too (no equal-width fallback, which has wc 0)
    words = out['regions'][0]['lines'][0]['words']
    assert [w['text'] for w in words] == ['ab', 'ab.'] and all(w['wc'] for w in words)
