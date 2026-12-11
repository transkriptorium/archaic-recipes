#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = []
# ///
"""Compare archaic-recipes's ALTO with the shipped pipeline's ALTO for the same pages (port of the BNE runner's compare_shipped.py).

  uv run oracle/compare_shipped.py --ours <dir of <pid>.alto.xml> --shipped <dir or .tar/.tar.gz of <pid>.alto.xml> [--subset] [--tol PX] [--max-cer 0.02]

Per page: TextBlock and TextLine ids identical, bboxes (HPOS VPOS WIDTH HEIGHT) equal within --tol pixels (default 0),
mean line-text CER over lines matched by id, missing and extra lines. Line text is the TextLine's String CONTENTs joined by one space,
CER = Levenshtein distance / length of the shipped text. Exit 0 only if every page is present on both sides, ids and geometry are
identical, and the mean CER over all matched lines is <= --max-cer.
Id comparison assumes identical upstream service answers: a layout service that answers differently changes block ids and the ids of lines placed by them.
--subset: the shipped side is a whole shard (tar); compare only the pages present in --ours."""
import argparse, os, sys, tarfile
import xml.etree.ElementTree as ET

BOX = ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT')
qn = lambda e: e.tag.rsplit('}', 1)[-1]


def lev(a, b):
    prev = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        cur = [i]
        for j, cb in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (ca != cb)))
        prev = cur
    return prev[-1]


def parse(xml):
    """-> (blocks {id: bbox}, lines {id: (bbox, text)}) of one ALTO page."""
    blocks, lines = {}, {}
    box = lambda e: tuple(float(e.get(k, 'nan')) for k in BOX)
    for e in ET.fromstring(xml).iter():
        if qn(e) == 'TextBlock':
            blocks[e.get('ID')] = box(e)
        elif qn(e) == 'TextLine':
            lines[e.get('ID')] = (box(e), ' '.join(s.get('CONTENT', '') for s in e if qn(s) == 'String'))
    return blocks, lines


def load(path):
    """{pid: alto text} from a directory or a tar(.gz) of <pid>.alto.xml (any folder inside the tar)."""
    out = {}
    if os.path.isdir(path):
        for f in os.listdir(path):
            if f.endswith('.alto.xml'):
                out[f[:-9]] = open(os.path.join(path, f), encoding='utf-8').read()
    else:
        with tarfile.open(path) as tf:
            for m in tf.getmembers():
                if m.isfile() and m.name.endswith('.alto.xml'):
                    out[os.path.basename(m.name)[:-9]] = tf.extractfile(m).read().decode('utf-8')
    return out


def same_box(a, b, tol):
    return all(abs(x - y) <= tol for x, y in zip(a, b))  # a NaN never compares equal


def compare_page(ours, shipped, tol=0.0):
    ob, ol = parse(ours); sb, sl = parse(shipped)
    r = dict(blocks_ids_identical=set(ob) == set(sb), lines_ids_identical=set(ol) == set(sl),
             missing_lines=sorted(set(sl) - set(ol)), extra_lines=sorted(set(ol) - set(sl)),
             block_bbox_diffs=sorted(i for i in set(ob) & set(sb) if not same_box(ob[i], sb[i], tol)),
             line_bbox_diffs=sorted(i for i in set(ol) & set(sl) if not same_box(ol[i][0], sl[i][0], tol)))
    cers = [lev(ol[i][1], sl[i][1]) / max(1, len(sl[i][1])) for i in set(ol) & set(sl)]
    r.update(matched=len(cers), cer_sum=sum(cers))
    r['identical'] = (r['blocks_ids_identical'] and r['lines_ids_identical'] and not r['block_bbox_diffs'] and not r['line_bbox_diffs'])
    return r


def compare(ours, shipped, tol=0.0, max_cer=0.02):
    only_ours, only_shipped = sorted(set(ours) - set(shipped)), sorted(set(shipped) - set(ours))
    pages = {p: compare_page(ours[p], shipped[p], tol) for p in sorted(set(ours) & set(shipped))}
    matched = sum(r['matched'] for r in pages.values())
    cer = sum(r['cer_sum'] for r in pages.values()) / max(1, matched)
    ok = bool(pages) and not only_ours and not only_shipped and all(r['identical'] for r in pages.values()) and cer <= max_cer
    return dict(pages=pages, only_ours=only_ours, only_shipped=only_shipped, matched_lines=matched, mean_cer=cer, ok=ok)


def report(res, max_cer=0.02):
    print(f"{'page':<70} {'ids':>5} {'bbox':>5} {'miss':>5} {'extra':>5} {'cer':>7}")
    for p, r in res['pages'].items():
        print(f"{p[-68:]:<70} {'ok' if r['blocks_ids_identical'] and r['lines_ids_identical'] else 'DIFF':>5} "
              f"{'ok' if not r['block_bbox_diffs'] and not r['line_bbox_diffs'] else 'DIFF':>5} {len(r['missing_lines']):>5} {len(r['extra_lines']):>5} "
              f"{r['cer_sum'] / max(1, r['matched']):>7.4f}")
    print(f"pages compared {len(res['pages'])}, only ours {len(res['only_ours'])}, only shipped {len(res['only_shipped'])}, "
          f"matched lines {res['matched_lines']}, mean line CER {res['mean_cer']:.4f} (limit {max_cer})")
    print('RESULT', 'OK' if res['ok'] else 'FAIL')


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--ours', required=True); ap.add_argument('--shipped', required=True)
    ap.add_argument('--subset', action='store_true')
    ap.add_argument('--tol', type=float, default=0.0, help='bbox tolerance in pixels')
    ap.add_argument('--max-cer', type=float, default=0.02)
    a = ap.parse_args()
    ours, shipped = load(a.ours), load(a.shipped)
    if a.subset:
        shipped = {p: x for p, x in shipped.items() if p in ours}
    res = compare(ours, shipped, a.tol, a.max_cer)
    report(res, a.max_cer)
    sys.exit(0 if res['ok'] else 1)


if __name__ == '__main__':
    main()
