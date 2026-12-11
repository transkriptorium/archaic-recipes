# source: archAIc printed-docs pipeline, runners/illus/grounding2.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""Grounding filter v2 (Vicent, 15 Nov). Flags only; the description text is never changed. Records carry "grounding_version": 2.
Source = the FULL page text (all ALTO lines) + caption + issue title + date + region_text (lettering Qwen read inside the region).
Names: the same capitalised-name extraction as v1 (grounding.py); a name is grounded when EACH of its capitalised words fold-matches
(case + accents) a word of the source, ignoring joiners (y, e, de, del, la, ...) and v1's stop words; words are split on spaces, hyphens and dots
("Madrid-Escorial" -> madrid, escorial). Spanish forms of foreign place names count as grounded when an English/original form from PLACES is in
the source (explicit table below, listed in the report). Dates: as v1 (impossible_dates kept), checked against the full source, which includes the issue date in Spanish (date_es).
Words hyphenated across line ends are also matched joined. Roman numerals and sentence-initial verbs (STOP2) are not names; a NAME match spanning a sentence end is split."""
import re, unicodedata
from grounding import fold, MESES, STOP, NAME, DATE
JOIN = {'y', 'e', 'de', 'del', 'la', 'las', 'los', 'el', 'da', 'von', 'van', 'en', 'a'}
# Spanish form -> forms that may appear in the printed text (folded)
PLACES = {
    'nueva york': ['new york', 'new-york', 'newyork', 'n. york', 'n.york'],
    'londres': ['london'],
    'paris': ['paris'],
    'filipinas': ['philippines', 'philipinas'],
    'estados unidos': ['united states', 'u. s.', 'u.s.', 'e. u.', 'ee. uu.', 'eeuu', 'estados-unidos'],
    'nueva orleans': ['new orleans', 'new-orleans'],
    'filadelfia': ['philadelphia'],
    'gran bretana': ['great britain', 'gran-bretana'],
    'inglaterra': ['england'],
    'alemania': ['germany', 'deutschland'],
    'munich': ['munchen', 'munich'],
    'viena': ['wien', 'vienna'],
    'bruselas': ['bruxelles', 'brussels'],
    'amberes': ['antwerpen', 'anvers'],
    'ginebra': ['geneve', 'geneva'],
    'lisboa': ['lisbon'],
    'burdeos': ['bordeaux'],
    'marsella': ['marseille'],
    'florencia': ['firenze', 'florence'],
    'napoles': ['napoli', 'naples'],
    'venecia': ['venezia', 'venice'],
    'roma': ['rome'],
    'berlin': ['berlin'],
    'moscu': ['moscow', 'moskva'],
    'pekin': ['peking', 'beijing'],
    'singapur': ['singapour', 'singapore'],
}
SPLIT = re.compile(r"[\s\-\.’']+")
STOP2 = STOP | {'acompanan', 'muestran', 'representan', 'aparecen', 'incluye', 'incluyen', 'destaca', 'destacan', 'segun', 'durante', 'siglo', 'todos', 'todas', 'cada', 'ambos', 'ambas', 'entre', 'tras', 'bajo', 'ademas', 'asimismo', 'finalmente'}
ROMAN = re.compile(r'^[IVXLCDM]+$')   # upper-case roman numerals only (siglo XIX), so 'Civil' is still a word
MES_N = ['enero', 'febrero', 'marzo', 'abril', 'mayo', 'junio', 'julio', 'agosto', 'septiembre', 'octubre', 'noviembre', 'diciembre']


def date_es(iso):
    """'1850-01-01' -> '1 de enero de 1850' (the issue date, so a description quoting it is grounded)"""
    try: y, m, d = iso[:10].split('-'); return f'{int(d)} de {MES_N[int(m) - 1]} de {int(y)}'
    except Exception: return ''


def words_of(src):
    """source words, plus the joined form of words hyphenated across a line end ("Gu- mersindo" -> gumersindo)"""
    f = fold(src); W = set(w for w in re.split(r'[^\w]+', f) if w)
    W |= {a + b for a, b in re.findall(r'(\w+)[-¬]\s+(\w+)', f)}
    return W


def ground2(desc, src):
    F = fold(src); W = words_of(src); ung = []; imp = []
    cands = []
    for m in NAME.finditer(desc):   # a match spanning a sentence end ("XIX. Acompaña") is split into its sentences
        cands += [c for c in re.split(r'\.\s+', m.group(0)) if c.strip(" .,'’-")]
    for cand in cands:
        cand = cand.strip(" .,'’-"); words = cand.split()
        if not words or (len(words) == 1 and (fold(cand) in STOP2 or len(cand) < 3)): continue
        if len(words) > 1 and fold(words[0]) in STOP: cand = ' '.join(words[1:])
        fc = fold(cand)
        if not fc or fc in STOP: continue
        cw = ' '.join(w for w in SPLIT.split(cand) if w and not ROMAN.match(w)); fc = fold(cw)
        for es, alts in PLACES.items():   # Spanish exonym grounded by a printed foreign form
            if es in fc and any(a in F for a in alts): fc = fc.replace(es, ' ')
        need = [w for w in SPLIT.split(fc) if w and w not in JOIN and w not in STOP2]
        if any(w not in W for w in need): ung.append(cand)
    for m in DATE.finditer(desc):
        if m.group(1):
            d, mes = int(m.group(1)), m.group(2).lower()
            if d > MESES.get(mes, 31): imp.append(m.group(0))
            if fold(f'{d} de {mes}') not in F and fold(m.group(0)) not in F: ung.append(m.group(0))
        elif m.group(4) and m.group(4) not in F: ung.append(m.group(4))
    return sorted(set(ung)), sorted(set(imp))
