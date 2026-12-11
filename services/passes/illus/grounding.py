# source: archAIc printed-docs pipeline, runners/illus/grounding.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""Post-generation grounding filter (from describe_v2.py, unchanged): capitalised names and dates in a description, fold-matched
(case + accents) against the source text given to the model; returns (ungrounded, impossible_dates). Flags only."""
import re, unicodedata
fold = lambda s: re.sub(r'\s+', ' ', ''.join(c for c in unicodedata.normalize('NFKD', s or '') if not unicodedata.combining(c)).lower()).strip()
MESES = dict(enero=31, febrero=29, marzo=31, abril=30, mayo=31, junio=30, julio=31, agosto=31, septiembre=30, setiembre=30, octubre=31, noviembre=30, diciembre=31)
STOP = set(fold(w) for w in 'La El Los Las Un Una Unos Unas En Esta Este Estos Estas Es Se Su Sus Al Del De Y A Con Por Para Que Como Sobre Junto Ilustración Imagen Grabado '
           'Dibujo Muestra Representa Aparece Acompaña Retrato Escena Vista Página Texto Pie No Puede Determinar Arriba Abajo Izquierda Derecha Centro Fondo Primer Plano '
           'También Además Varios Varias Dos Tres Un Una Otra Otro Parece Probablemente Posiblemente Revista Periódico Anuncio Artículo Título'.split())
NAME = re.compile(r"\b[A-ZÁÉÍÓÚÑÜ][\wáéíóúñüàèìòùç'’\.-]*(?:\s+(?:de|del|la|las|los|y|el|da|von|van)?\s*[A-ZÁÉÍÓÚÑÜ][\wáéíóúñüàèìòùç'’\.-]*)*")
DATE = re.compile(r'\b(\d{1,2})\s+de\s+(' + '|'.join(MESES) + r')\b(?:\s+de\s+(\d{3,4}))?|\b(1[5-9]\d\d)\b', re.I)


def ground(desc, src):
    F = fold(src); ung = []; imp = []
    for m in NAME.finditer(desc):
        cand = m.group(0).strip(" .,'’-"); words = cand.split()
        if len(words) == 1 and (fold(cand) in STOP or len(cand) < 3): continue
        if len(words) > 1 and fold(words[0]) in STOP: cand = ' '.join(words[1:])
        if fold(cand) and fold(cand) not in STOP and fold(cand) not in F: ung.append(cand)
    for m in DATE.finditer(desc):
        if m.group(1):
            d, mes = int(m.group(1)), m.group(2).lower()
            if d > MESES.get(mes, 31): imp.append(m.group(0))
            if fold(f'{d} de {mes}') not in F and fold(m.group(0)) not in F: ung.append(m.group(0))
        elif m.group(4) and m.group(4) not in F: ung.append(m.group(4))
    return sorted(set(ung)), sorted(set(imp))


