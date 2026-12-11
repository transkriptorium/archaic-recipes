# source: archAIc printed-docs pipeline, runners/bne/book_closing.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""30 Nov (Vicent, cell-IoU test): where the closing formula starts inside a Gipuzkoa table block. The clerk closes the month's index with
'No habiendo en el protocolo otras escrituras que las contenidas en el presente estado, lo firmo en ... a ... de mil novecientos ...' written
across the printed columns; the reader reads it piece by piece per column, often badly, so the test is a window over physical lines (the
block's TextLines grouped by height): a line with a closing term whose window of WIN lines scores >= NEED (a strong phrase scores 3, 'no haber'
2, a weak term 1 each, distinct). Measured on 40 hand-checked pages: no table line triggers it. When the clerk drew a rule across the table
just above that line (within RULE_BACK line pitches), the closing starts at the rule (its first line may read as nothing).
closing_top(im, x, y, w, h, lines, ns) -> page y where the closing starts, or None; closing_end(...) -> page y where entries resume
below it (a new month: an order number at the table's left after the closing and its heading), or None."""
import os, re
import numpy as np

STRONG3 = re.compile(r'no\s+habiendo|no\s+haber\b|habi[eé]ndose|doy\s+fe|lo\s+firmo|certifico', re.I)   # 1 Dec: 'en testimonio' dropped (a deed's text in 23879); closings using it also say 'lo firmo'
STRONG2 = re.compile(r'(?!)', re.I)   # (unused)
WEAK = re.compile(r'habiendo|protocol(?!iz)|escrituras|escriban|contenidas|comprendid|presente|estado|firmo|autoriz|documentos|instrumentos|expresad|durante|siguen|ochocientos|novecientos|notari|\bde\s+mil\b', re.I)
LEFT_FRAC = float(os.environ.get('BC_LEFT_FRAC', '0.12')); MIN_AFTER = int(os.environ.get('BC_MIN_AFTER', '4')); MIN_GAP = float(os.environ.get('BC_MIN_GAP', '300'))
TITLE = re.compile(r'colegio|distrito|residencia|[ií]ndice|matrices|notar[ií]a\s+de', re.I)
WIN = int(os.environ.get('BC_WIN', '3')); NEED = int(os.environ.get('BC_NEED', '3')); RULE_BACK = float(os.environ.get('BC_RULE_BACK', '3')); CONT_GAP = float(os.environ.get('BC_CONT_GAP', '1.8')); BETWEEN_MAX = int(os.environ.get('BC_BETWEEN_MAX', '1')); SPAN = float(os.environ.get('BC_SPAN', '0.5'))


def score(t):
    s = 3 * len(STRONG3.findall(t)) + 2 * len(STRONG2.findall(t)); t = STRONG2.sub(' ', STRONG3.sub(' ', t))
    return s + len(set(m.group(0).lower() for m in WEAK.finditer(t)))


def closing_top(im, x, y, w, h, lines, ns):
    L = []
    for tl in lines:
        ly, lh = float(tl.get('VPOS')), float(tl.get('HEIGHT'))
        L.append((ly + lh / 2, lh, ly, float(tl.get('HPOS')), ' '.join(s.get('CONTENT') or '' for s in tl.findall(ns + 'String')), float(tl.get('WIDTH') or 0)))
    L.sort(key=lambda l: l[0]); phys = []
    for l in L:
        if phys and abs(l[0] - phys[-1][-1][0]) < 0.5 * l[1]: phys[-1].append(l)
        else: phys.append([l])
    if not phys: return None
    texts = [' '.join(l[4] for l in sorted(P, key=lambda l: l[3])) for P in phys]; S = [score(t) for t in texts]
    def wide(P):   # 1 Dec (14733: a deed's date 'de mil ochocientos' in the object column scored as a closing): the closing is written across the
        # columns, so the lettered pieces of one of its physical lines cover >= SPAN of the block's width; ditto marks and numbers do not count
        q = [l for l in P if sum(ch.isalpha() for ch in l[4]) >= 3]
        return bool(q) and max(l[3] + l[5] for l in q) - min(l[3] for l in q) >= SPAN * w
    i = next((j for j in range(len(S)) if S[j] >= 1 and sum(S[j:j + WIN]) >= NEED and not TITLE.search(' '.join(texts[j:j + WIN])) and any(wide(P) for P in phys[j:j + WIN])), None)   # the printed / written title is not a closing
    if i is None: return None
    top = min(l[2] for l in phys[i]); cy = [float(np.mean([l[0] for l in P])) for P in phys]
    pitch = float(np.median(np.diff(cy))) if len(cy) > 2 else 2.0 * float(np.median([l[1] for P in phys for l in P]))
    # a pen rule drawn across the block just above the closing (book_grid's rule test: solid, >= 2 px, crossing the table): the closing
    # starts there when only its own first lines (<= 2, no wider gap than CONT_GAP pitches) lie between the rule and the first scored line
    import book_grid as BG_
    ya = int(max(y, top - RULE_BACK * pitch)); yb = int(top)
    if yb - ya > 10:
        g = np.asarray(im.crop((x, ya, x + w, yb)).convert('L')); ink = (g < 128).astype(np.uint8)
        for c, d in sorted(BG_._hrules(ink, 0, w, w), key=lambda h: -(h[0] + h[1] * w / 2)):
            r = ya + c + d * w / 2
            between = sorted(cc for cc in cy[:i] if r < cc < yb)
            chain = between + [float(np.mean([l[0] for l in phys[i]]))]
            if len(between) <= BETWEEN_MAX and all(b_ - a_ < CONT_GAP * pitch for a_, b_ in zip([r] + chain, chain)): return float(r + 3)
            break
    return float(top)


MONTH = re.compile(r'\b(enero|febrero|marzo|abril|mayo|junio|julio|agosto|se[pt]+iembre|octubre|noviembre|diciembre|mes\s+de)\b', re.I)
NUMSTART = re.compile(r'^(\d{1,4}[.,º°]?|cient[oa]s?|cien|doscient|trescient|cuatrocient|quinient|seiscient|setecient|ochocient|novecient|mil|uno|una|dos|tres|cuatro|cinco|seis|siete|ocho|nueve|diez|once|doce|trece|catorce|quince|diec|veint|treinta|cuarenta|cincuenta|sesenta|setenta|ochenta|noventa)', re.I)


def closing_end(im, x, y, w, h, lines, ns, yc):
    """the first line below the closing (yc) that opens an entry: its leftmost piece lies in the table's left LEFT_FRAC and starts with a
    number (digits or a number in words), with at least MIN_AFTER more lines below it; None = the closing runs to the table's end"""
    L = sorted(((float(tl.get('VPOS')), float(tl.get('HPOS')), ' '.join(s_.get('CONTENT') or '' for s_ in tl.findall(ns + 'String')).strip()) for tl in lines), key=lambda t: t[0])
    below = [t for t in L if t[0] > yc + 20]
    for i, (ly, lx, txt) in enumerate(below):
        if MONTH.search(txt) or MONTH.search(' '.join(t[2] for t in below[i:i + 3] if abs(t[0] - ly) < 40)): continue   # the new month's heading ('Siguen el mes de ...')
        if lx < x + LEFT_FRAC * w and NUMSTART.match(txt) and len(below) - i - 1 >= MIN_AFTER and ly > yc + MIN_GAP: return ly - 5
    return None
