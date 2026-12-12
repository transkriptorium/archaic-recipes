#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# ///
"""Python oracle for the grounding filter of the describe transform (CPU only, run locally).

  uv run oracle/describe_vectors.py     # writes fixtures/bne/oracle/describe_vectors.json

Imports services/passes/illus/grounding.py and grounding2.py as they are (stdlib only). Each case holds the description, the source text and what
ground, ground2 and date_es return: Spanish dates (valid, impossible, unsupported, bare years), places and their foreign forms, names, stop words,
titles, roman numerals, hyphenated words, sentence-end splits and the issue date.
"""
import itertools, json, pathlib, sys

REPO = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "services/passes/illus"))
import grounding as G, grounding2 as G2

DESCS = [
    "La ilustración muestra a Pedro Gómez en Londres el 12 de marzo de 1850.",
    "Retrato de Don Juan de la Cruz y Doña María del Pilar, en Nueva York.",
    "El 32 de febrero de 1850 y el 30 de febrero, también el 31 de abril; el 29 de febrero.",
    "Imagen del siglo XIX. Acompaña un anuncio de Luis Diez y Diez en Valladolid.",
    "Grabado de la Plaza de San Marcos en Venecia, hacia 1795 y 1903.",
    "Vista de Munich, Viena y Bruselas; Burdeos y Marsella también aparecen.",
    "El Cavallero Gumersindo Azcárate, Madrid-Escorial, U.S.A. y ee. uu.",
    "ÁLVARO DE BAZÁN y su hijo; La Habana; Estados Unidos; Gran Bretaña e Inglaterra.",
    "No se puede determinar. Tampoco Se puede. Y Además.",
    "Muestra a Fulano. Representa a Mengano de Tal. Segun Zutano, ademas Perengano.",
    "El 5 de SETIEMBRE de 1840, 7 de Septiembre y 3 de enero.",
    "Mr. Smith, St. Louis, N. York, New-York; Dª Juana y D. Pedro.",
    "Ilustración de Ca-sa Pérez; calle de Atocha, núm. 7.",
    "",
    "sin mayúsculas ni fechas",
    "El １５ de mayo de 1850 y el ３２ de mayo; ٣ de enero.",
    "X Y; AB; Ñu; ÑANDÚ y el Ñandú.",
]
SRCS = [
    "",
    "pedro gomez Londres 1850 marzo",
    "El Pedro Gómez compra en London el 12 de marzo de 1850. Luis Diez y Diez, Valladolid.",
    "Gu- mersindo Azcárate, Madrid Escorial. Nueva York y Nueva Orleans.",
    "NEW YORK. Philadelphia. Wien. Munchen. Bruxelles. Bordeaux. Marseille. Venezia. San Marcos 1795",
    "Europa 1 de enero de 1850 Estados Unidos United States Great Britain England Rome",
    "La Plaza de la Cruz; Atocha, num. 7. Casa Perez.",
    "Juana Pedro Smith St. Louis.",
    "15 de mayo; 5 de septiembre de 1840 y 7 de septiembre, 3 de enero",
]
cases = [{"desc": d, "src": s, "ground": list(map(list, G.ground(d, s))), "ground2": list(map(list, G2.ground2(d, s)))}
         for d, s in itertools.product(DESCS, SRCS)]
dates = ["1850-01-01", "1850-12-31", "2026-12-11T10:00:00", "", "1850", "1850-13-01", "1850-00-05", "0001-02-03", "18-5-1", "1850-1-1x", "abc-de-fg",
         "1850-01", "1850-01-01-02", " 1850-+1-1", "1999-07-09 extra", "x"]
out = {"cases": cases, "date_es": [{"iso": d, "want": G2.date_es(d)} for d in dates]}
dst = REPO / "fixtures/bne/oracle/describe_vectors.json"
dst.write_text(json.dumps(out, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
print(dst, len(cases), len(dates), dst.stat().st_size, "bytes")
