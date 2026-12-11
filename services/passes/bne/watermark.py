# source: archAIc printed-docs pipeline, runners/bne/watermark.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""BNE watermark rule (Vicent, 15 Nov). Runs on the FINAL ALTO text (after qwen_lines.py). ALTO-only change, no re-OCR.
A line is the library watermark if, after NFKD accent stripping (for the match only) and case-insensitively:
  A) ^\\s*(©|\\(c\\))?\\s*Biblioteca\\s+Nacional(\\s+de\\s+Espa\\w*)?\\.?\\s*$   (Nacional required), or
  B) ^\\s*(©|\\(c\\))\\s*Biblioteca\\.?\\s*$                             (bare Biblioteca only with © / (c)),
  A') ^\\s*(©|\\(c\\))?\\s*Biblioteca(\\s+N\\w*(\\s+de(\\s+E\\w*)?)?)?\\.?\\s*$  only when the polygon's vertical centre is in the bottom 5% (y >= 0.95; clipped).
Such a line goes into a TextBlock TYPE="stamp": if its block is already a stamp block holding only watermark lines, nothing moves; otherwise
the line is split out into its OWN TextBlock TYPE="stamp" (Shape/Polygon = the line's polygon, TAGREFS LT_stamp), placed right after its
old block; an emptied block is removed. Bare ^\\s*Biblioteca\\.?\\s*$ without © is a real heading and stays text (counted, with position).
Usage: watermark.py <shard_dir>  -> rewrites the ALTOs, writes <shard_dir>/watermark_stats.json"""
import sys, os, re, json, glob, unicodedata
from lxml import etree as ET
RE_A = re.compile(r'^\s*(©|\(c\))?\s*Biblioteca\s+Nacional(\s+de\s+Espa\w*)?\.?\s*$', re.I)
RE_B = re.compile(r'^\s*(©|\(c\))\s*Biblioteca\.?\s*$', re.I)
RE_A2 = re.compile(r'^\s*(©|\(c\))?\s*Biblioteca(\s+N\w*(\s+de(\s+E\w*)?)?)?\.?\s*$', re.I)   # A': clipped watermark, bottom 5% only
BOTTOM = 0.95
RE_BARE = re.compile(r'^\s*Biblioteca\.?\s*$', re.I)
qn = lambda e: e.tag.split('}')[-1]


def norm(s):
    """NFKD, combining marks removed (match only); © kept"""
    return ''.join(c for c in unicodedata.normalize('NFKD', s or '') if not unicodedata.combining(c))


def classify(text, yc=None):
    """yc = vertical centre of the line's polygon / page height (None: unknown -> A' never applies)"""
    t = norm(text)
    if RE_A.match(t): return 'A'
    if RE_B.match(t): return 'B'
    if yc is not None and yc >= BOTTOM and RE_A2.match(t): return 'A2'
    if RE_BARE.match(t): return 'bare'
    return None


def ycentre(tl, PH, q):
    pe = tl.find(f'{q("Shape")}/{q("Polygon")}')
    if pe is not None:
        ys = [float(p.split(',')[1]) for p in pe.get('POINTS').split()]; return (min(ys) + max(ys)) / 2 / PH
    return (float(tl.get('VPOS')) + float(tl.get('HEIGHT')) / 2) / PH


def line_text(tl):
    return ' '.join(s.get('CONTENT', '') for s in tl if qn(s) == 'String')


def run(d):
    st = dict(pages=0, watermark_lines=0, hits_A=0, hits_B=0, hits_A2=0, watermark_splits=0, already_stamp=0, blocks_removed=0, bare_biblioteca_text=0,
              bare_biblioteca_bottom10=0, examples_A=[], examples_B=[], examples_A2=[], examples_bare=[])
    for f in sorted(glob.glob(f'{d}/*.alto.xml')):
        tree = ET.parse(f); root = tree.getroot(); ns = root.tag[1:].split('}')[0]; q = lambda t: f'{{{ns}}}{t}'; st['pages'] += 1; changed = False
        page = root.find(f'.//{q("Page")}'); PH = float(page.get('HEIGHT') or 1)
        tags = root.find(q('Tags'))
        for tl in list(root.iter(q('TextLine'))):
            txt = line_text(tl); c = classify(txt, ycentre(tl, PH, q))
            if c is None: continue
            if c == 'bare':
                st['bare_biblioteca_text'] += 1; bottom = float(tl.get('VPOS')) > 0.9 * PH; st['bare_biblioteca_bottom10'] += bottom
                if len(st['examples_bare']) < 5: st['examples_bare'].append(dict(page=os.path.basename(f)[:-9], text=txt, bottom10=bottom))
                continue
            st['watermark_lines'] += 1; st['hits_' + c] += 1
            if len(st['examples_' + c]) < 5: st['examples_' + c].append(dict(page=os.path.basename(f)[:-9], text=txt))
            blk = tl.getparent()
            others = [x for x in blk if qn(x) == 'TextLine' and x is not tl]
            if blk.get('TYPE') == 'stamp' and all(classify(line_text(x), ycentre(x, PH, q)) in ('A', 'B', 'A2') for x in others):
                st['already_stamp'] += 1; continue
            nb = ET.Element(q('TextBlock')); nb.set('ID', f"{blk.get('ID')}_wm{st['watermark_splits']}"); nb.set('TYPE', 'stamp'); nb.set('TAGREFS', 'LT_stamp')
            for k in ('HPOS', 'VPOS', 'WIDTH', 'HEIGHT'): nb.set(k, tl.get(k))
            pe = tl.find(f'{q("Shape")}/{q("Polygon")}')
            if pe is not None:
                sh = ET.SubElement(nb, q('Shape')); ET.SubElement(sh, q('Polygon')).set('POINTS', pe.get('POINTS'))
            blk.remove(tl); nb.append(tl); blk.addnext(nb); st['watermark_splits'] += 1; changed = True
            if not any(qn(x) == 'TextLine' for x in blk):
                blk.getparent().remove(blk); st['blocks_removed'] += 1
            if tags is not None and not any(t.get('ID') == 'LT_stamp' for t in tags):
                t = ET.SubElement(tags, q('LayoutTag')); t.set('ID', 'LT_stamp'); t.set('TYPE', 'pp_doclayout_plus_l'); t.set('LABEL', 'stamp')
        if changed: tree.write(f, encoding='utf-8', xml_declaration=True)
    json.dump(st, open(f'{d}/watermark_stats.json', 'w'), indent=1, ensure_ascii=False)
    return st


if __name__ == '__main__':
    print('WATERMARK', json.dumps(run(sys.argv[1]), ensure_ascii=False), flush=True)
