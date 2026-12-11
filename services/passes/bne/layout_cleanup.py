# source: archAIc printed-docs pipeline, runners/bne/layout_cleanup.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""23 Nov (Vicent): two clean-ups of the layout fix's SYNTHETIC blocks (layout_fix.fix_orphans, ID "block_syn*"). PP-DocLayout's own blocks are
never touched. ALTO in place; counters returned. Library: cleanup(root, W, H, image=None, P=None). Run after layout_fix (production) or on a
shipped shard (re-emit, no OCR).

(a) neighbour_page: scans often include a strip of the facing page; PERO reads its cut-off lines and the layout fix gives them synthetic blocks.
    Print area = the x-range of PP's own blocks with >= 2 lines. A synthetic block lying entirely outside it (by >= NB_PAD_LH x the median line
    height) AND touching the image edge (within NB_EDGE_FRAC of the width) OR separated from the print area by a gutter shadow (a column band
    whose mean grey is < NB_SHADOW) is retyped TYPE="neighbour_page" (TAGREFS SYN_neighbour_page) and moved to the END of the PrintSpace, out of
    the page's reading order; its text stays in the ALTO. Consumers skip it (descriptions context, zones).
(b) fragmented lists: synthetic TYPE="text" blocks that overlap or nearly touch (vertical gap < MG_GAP_LH x line height, horizontal gap <
    MG_XGAP_LH x line height) and whose union does not cover a PP block or illustration (> MG_FOREIGN of the union's area) are merged into ONE
    block (the first one, TAGREFS SYN_t1_mergelist); its lines in top-to-bottom, then left-to-right order."""
import collections
from lxml import etree as ET
import numpy as np
import layout_fix as LF

qn = lambda e: e.tag.split('}')[-1]
P = dict(NB_PAD_LH=0.5, NB_GAP_LH=3.0, NB_GAP_MIN_LH=1.0, NB_CUT_FRAC=0.5, NB_EDGE_FRAC=0.03, NB_SHADOW=70.0, NB_SHADOW_W_LH=1.0, MG_GAP_LH=1.0, MG_XGAP_LH=1.5, MG_FOREIGN=0.05, MG_SIDE_MAX_LINES=3)


def _xy(e): x, y, w, h = (float(e.get(k) or 0) for k in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')); return [x, y, x + w, y + h]


def _inter(a, b): return max(0.0, min(a[2], b[2]) - max(a[0], b[0])) * max(0.0, min(a[3], b[3]) - max(a[1], b[1]))


def cleanup(root, W, H, image=None, P_=None):
    p = dict(P, **(P_ or {})); st = collections.Counter()
    ps = next((e for e in root.iter() if qn(e) == 'PrintSpace'), None)
    if ps is None: return dict(st)
    ns = LF._ns(root)
    blocks = [b for b in ps if qn(b) == 'TextBlock']
    syn = [b for b in blocks if (b.get('ID') or '').startswith('block_syn')]
    if not syn: return dict(st)
    real = [b for b in blocks if b not in syn and b.get('TYPE') not in ('stamp',) and sum(1 for l in b if qn(l) == 'TextLine') >= 2]
    illus = [e for e in ps if qn(e) in ('Illustration', 'GraphicalElement')]
    lines = [l for b in blocks for l in b if qn(l) == 'TextLine']
    lh = float(np.median([_xy(l)[3] - _xy(l)[1] for l in lines])) if lines else 20.0
    # (a) neighbour page
    if real or image is not None:
        # print area from PP's own blocks; a page without any (a blank verso with a strip of the facing page): the centre column of the image,
        # so only an edge block beyond a gutter shadow can qualify
        px0 = min(_xy(b)[0] for b in real) if real else 0.45 * W; px1 = max(_xy(b)[2] for b in real) if real else 0.55 * W; pad = p['NB_PAD_LH'] * lh
        g = np.asarray(image.convert('L'), dtype=np.float32) if image is not None else None
        def _retype(b):
            b.set('TYPE', 'neighbour_page'); tid = LF._tag(root, 'neighbour_page', ns)
            b.set('TAGREFS', ' '.join([t for t in (b.get('TAGREFS') or '').split() if t.startswith('LT_')] + [tid]))
            ps.remove(b); ps.append(b)
            st['neighbour_page_blocks'] += 1; st['neighbour_page_lines'] += sum(1 for l in b if qn(l) == 'TextLine')
        side_hit = set(); pending = []
        for b in syn:
            bx = _xy(b)
            left, right = bx[2] <= px0 - pad, bx[0] >= px1 + pad
            if not (left or right): continue
            pending.append((b, left))
            edge = bx[0] <= p['NB_EDGE_FRAC'] * W or bx[2] >= (1 - p['NB_EDGE_FRAC']) * W
            shadow = False
            if g is not None:
                a, z = (int(bx[2]), int(px0)) if left else (int(px1), int(bx[0]))
                y0, y1 = max(0, int(bx[1])), min(g.shape[0], int(bx[3]) + 1)
                if z > a + 1 and y1 > y0:   # a gutter SHADOW is a wide dark band (>= NB_SHADOW_W_LH line heights), not a printed column rule
                    dk = g[y0:y1, a:z].mean(axis=0) < p['NB_SHADOW']; run = best = 0
                    for v in dk: run = run + 1 if v else 0; best = max(best, run)
                    shadow = best >= p['NB_SHADOW_W_LH'] * lh
            gap_ = (px0 - bx[2]) if left else (bx[0] - px1)   # a facing page lies beyond a PAGE gutter, wider than a column gutter
            # cut-off lines: a facing-page strip's lines run INTO the image edge (truncated), a real outer column's lines do not
            ls_ = [_xy(l) for l in b if qn(l) == 'TextLine']; ew = p['NB_EDGE_FRAC'] * W
            cut = sum(1 for lb in ls_ if (lb[0] <= ew if left else lb[2] >= W - ew)) / max(1, len(ls_))
            strip = edge and real and (gap_ >= p['NB_GAP_LH'] * lh or (gap_ >= p['NB_GAP_MIN_LH'] * lh and cut >= p['NB_CUT_FRAC']))
            if not (strip or shadow): continue   # without PP blocks the shadow is required
            _retype(b); side_hit.add(left); st['neighbour_edge' if edge else 'neighbour_shadow'] += 1
        # once a strip on one side is the facing page, the other synthetic blocks beyond the print area on THAT side are too
        inner = {}   # the inner edge of the retyped strips per side: the gutter
        for b in ps:
            if qn(b) == 'TextBlock' and b.get('TYPE') == 'neighbour_page':
                bx = _xy(b); lft = bx[2] <= px0
                inner[lft] = max(inner.get(lft, -1e9), bx[2]) if lft else min(inner.get(lft, 1e9), bx[0])
        for b, left in pending:
            if b.get('TYPE') == 'neighbour_page' or left not in side_hit: continue
            bx = _xy(b)
            if (left and bx[2] <= inner[True] + lh) or (not left and bx[0] >= inner[False] - lh): _retype(b); st['neighbour_side'] += 1
    # (b) merge fragmented synthetic text blocks
    cand = [b for b in syn if b.get('TYPE') == 'text']
    boxes = [_xy(b) for b in cand]; par = list(range(len(cand)))
    def f(i):
        while par[i] != i: par[i] = par[par[i]]; i = par[i]
        return i
    others = [_xy(b) for b in real] + [_xy(e) for e in illus]
    for i in range(len(cand)):
        for j in range(i + 1, len(cand)):
            a, b = boxes[i], boxes[j]
            vg = max(a[1], b[1]) - min(a[3], b[3]); hg = max(a[0], b[0]) - min(a[2], b[2])
            if vg > p['MG_GAP_LH'] * lh or hg > p['MG_XGAP_LH'] * lh: continue
            if hg > 0:   # side by side (no x-overlap): only a small fragment joins (a brace label / "De cada cosa"), never two text columns
                na = sum(1 for l in cand[i] if qn(l) == 'TextLine'); nb = sum(1 for l in cand[j] if qn(l) == 'TextLine')
                if min(na, nb) > p['MG_SIDE_MAX_LINES']: continue
            u = [min(a[0], b[0]), min(a[1], b[1]), max(a[2], b[2]), max(a[3], b[3])]; ua = max(1.0, (u[2] - u[0]) * (u[3] - u[1]))
            if any(_inter(u, o) > p['MG_FOREIGN'] * ua for o in others): continue
            par[f(i)] = f(j)
    groups = collections.defaultdict(list)
    for i in range(len(cand)): groups[f(i)].append(i)
    for g_ in groups.values():
        if len(g_) < 2: continue
        bl = [cand[i] for i in sorted(g_, key=lambda i: list(ps).index(cand[i]))]; head = bl[0]
        ls = [l for b in bl for l in b if qn(l) == 'TextLine']
        for b in bl:
            for l in [l for l in b if qn(l) == 'TextLine']: b.remove(l)
        for l in sorted(ls, key=lambda l: ((_xy(l)[1] + _xy(l)[3]) / 2 // max(1.0, 0.5 * lh), _xy(l)[0])): head.append(l)
        tid = LF._tag(root, 't1_mergelist', ns); head.set('TAGREFS', ' '.join(sorted(set((head.get('TAGREFS') or '').split()) | {tid})))
        for sh in [e for e in head if qn(e) == 'Shape']: head.remove(sh)   # the old block outline no longer fits
        LF._refit(head)
        for b in bl[1:]: ps.remove(b)
        st['merged_groups'] += 1; st['merged_blocks'] += len(bl); st['merged_lines'] += len(ls)
    return dict(st)
