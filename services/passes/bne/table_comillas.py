# source: archAIc printed-docs pipeline, runners/bne/table_comillas.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""21 Nov (gd-main convention; TEST with TABLES=1): ditto tags on table cells, run after abbr_pass. venv: any (lxml).
OtherTag TYPE="ditto" LABEL="$COMILLAS" DESCRIPTION="confidence=x.xx" (ID COMILLAS_c<100*conf>), TAGREFS on the ditto String and its cell TextBlock.
conf 1.0: id./idem/ídem anywhere, a leading dash followed by text ("— de China"), or a quotation mark in a quote-only cell whose marks' centre lies in the central QUOTE_MIDDLE_FRAC of the cell width;
EDGE_QUOTE_CONF for any other quotation mark. CONTENT and expansions unchanged. Usage: table_comillas.py <shard_dir>  -> <shard_dir>/comillas_stats.json"""
import sys, os, re, glob, json, collections
from lxml import etree as ET
QUOTE_MIDDLE_FRAC = float(os.environ.get('QUOTE_MIDDLE_FRAC', '0.5')); EDGE_QUOTE_CONF = float(os.environ.get('EDGE_QUOTE_CONF', '0.5'))
DASH = re.compile(r'^[—–-]+$'); QUOTE = re.compile(r'^[“”"„〃\'`´,]+$'); IDEM = re.compile(r'^(id\.?|idem\.?|ídem\.?)$', re.I)
qn = lambda e: e.tag.split('}')[-1]; st = collections.Counter()
for f in sorted(glob.glob(f'{sys.argv[1]}/*.alto.xml')):
    tree = ET.parse(f); root = tree.getroot(); ns = root.tag.split('}')[0] + '}'; tagged = {}
    for b in root.iter(ns + 'TextBlock'):
        if b.get('TYPE') != 'table_cell': continue
        ss = list(b.iter(ns + 'String')); t = [s.get('CONTENT', '') for s in ss]
        if not t: continue
        mid = False
        if all(QUOTE.match(w) for w in t):
            cx = sum(float(s.get('HPOS')) + float(s.get('WIDTH')) / 2 for s in ss) / len(ss); a = float(b.get('HPOS')); w = max(1.0, float(b.get('WIDTH')))
            mid = abs((cx - a) / w - 0.5) <= QUOTE_MIDDLE_FRAC / 2; st['quote_cells_middle' if mid else 'quote_cells_edge'] += 1
        confs = set()
        for n_, (s, w) in enumerate(zip(ss, t)):
            # 21 Nov (Vicent): a dash at the START of a cell followed by text ("— de China") repeats the head word(s) of the entry above: conf 1.0
            if n_ == 0 and DASH.match(w) and len(t) > 1: c = 1.0; st['leading_dash'] += 1
            elif n_ == 0 and re.match(r'^[—–]\w', w): c = 1.0; st['leading_dash_attached'] += 1   # "—de": the dash is glued to the word in one String (tagged, counted)
            else: c = 1.0 if (IDEM.match(w) or IDEM.match(re.sub(r'[.·…_]{2,}[.·…_\s]*$', '.', w))) else (1.0 if mid else EDGE_QUOTE_CONF) if QUOTE.match(w) else None   # 23 Nov: 'Idem.........' (leaders glued) is Idem
            if c is None: continue
            tid = f'COMILLAS_c{int(round(100 * c))}'; s.set('TAGREFS', ((s.get('TAGREFS') or '') + ' ' + tid).strip()); confs.add(c); tagged[tid] = c
            st['strings_conf_1' if c == 1.0 else 'strings_conf_edge'] += 1
        if confs:
            b.set('TAGREFS', ((b.get('TAGREFS') or '') + ' ' + ' '.join(f'COMILLAS_c{int(round(100 * c))}' for c in sorted(confs, reverse=True))).strip()); st['cells_tagged'] += 1
            st['partial_cells'] += not all(IDEM.match(w) or QUOTE.match(w) for w in t) and not (DASH.match(t[0]) and len(t) > 1)
    if tagged:
        tags = root.find(ns + 'Tags')
        if tags is None:
            tags = ET.Element(ns + 'Tags'); lay = root.find(ns + 'Layout'); root.insert(list(root).index(lay), tags)
        have = {e.get('ID') for e in tags}
        for tid, c in sorted(tagged.items(), key=lambda x: -x[1]):
            if tid not in have: ET.SubElement(tags, ns + 'OtherTag', ID=tid, TYPE='ditto', LABEL='$COMILLAS', DESCRIPTION=f'confidence={c:.2f}')
        tree.write(f, encoding='utf-8', xml_declaration=True); st['pages_tagged'] += 1
json.dump(dict(st, quote_middle_frac=QUOTE_MIDDLE_FRAC, edge_quote_conf=EDGE_QUOTE_CONF), open(f'{sys.argv[1]}/comillas_stats.json', 'w'), indent=1); print('COMILLAS', json.dumps(dict(st)))
