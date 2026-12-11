#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# ///
"""Python oracle for the guards of the read_lines transform (CPU only, run locally).

  uv run oracle/read_lines_guard_vectors.py     # writes fixtures/bne/oracle/read_lines_guard_vectors.json

loop_guard.py is imported as it is; the text helpers of qwen_lines.py (homofold, nonlatin, fold, the dash, BE6 and repeat-run rules and the
newline segment choice) are lifted from its source by AST, since the script cannot be imported (it needs vLLM and reads argv).
Each case holds the input and what the Python returns for it.
"""
import ast, difflib, json, pathlib, re, sys, unicodedata

REPO = pathlib.Path(__file__).resolve().parent.parent
BNE = REPO / "services/passes/bne"
sys.path.insert(0, str(BNE))
import loop_guard as lg

src = (BNE / "qwen_lines.py").read_text(encoding="utf-8")
WANT = {"HOMO", "BE6", "DASH", "REP", "islatin", "fold", "homofold", "nonlatin", "cer"}
keep = []
for n in ast.parse(src).body:
    names = [t.id for t in n.targets if isinstance(t, ast.Name)] if isinstance(n, ast.Assign) else [n.name] if isinstance(n, ast.FunctionDef) else []
    if WANT & set(names):
        keep.append(n)
ns = {"re": re, "unicodedata": unicodedata, "difflib": difflib}
exec(compile(ast.Module(keep, []), "qwen_lines_helpers", "exec"), ns)

LONG = "x" * 80
CASES = [  # (qwen, pero, cap_hit)
    ("", "", False), ("Hola mundo", "Hola mundo", False), ("a" * 61, "a", False), ("palabra " + "b" * 61, "palabra", False),
    ("abcabcabcabcabcabcabcabcabcabcabc", "abc", False), ("ab" * 20, "ab ab", False), ("a" * 60, "a", False), ("a" * 59, "aa", False),
    (". . . . . . . . . . . . . . . . . . . .", "x", False), ("- - - - - - - - - - - - - -", "ab", False),
    ("=====================================================", "=", False), ("ab ab ab ab ab ab ab ab ab", "ab", False),
    ("12345 12345 12345 12345 12345 12345 12345", "12345", False),
    ("x" * 100, "x", False), ("hola " * 12, "hola", False), ("short", "a very long pero reading of the line that is here", False),
    ("The image shows a page", "x", False), ("There is no text in the image", "x", False), ("no text visible", "x", False),
    ("Output exactly one line", "x", False), ("There is no lettering", "y", False), ("the image is blurred", "x", False),
    ("PPPPPPP", "PP", False), ("PPPPPPP", "PPPPPPP", False), ("1000000000", "1000", False), ("ÁÁÁÁÁ abc", "x", False), ("aaaa", "a", False),
    ("a" * 5 + "_" * 6, "b", False), ("texto largo", "texto", True), ("", "", True), ("hola", "hola", True),
    ("Valentín Gómez. . . . . . . . . . . .", "Valentín Gómez. . . . 9", True), ("Idem" + "•" * 14, "Idem", True),
    ("más texto aquí . . . . . . . . . . . . . . .", "más texto aquí", True), ("a" * 30 + "ab" * 30, "x", False),
    # boundaries: ink == 2*ink(p)+20 (24) and one more; a 28 and a 30 character run of a two-letter unit
    ("abcdefghijklmnopqrstuvwx", "ab", False), ("abcdefghijklmnopqrstuvwxy", "ab", False),
    ("ab" * 14, "ab" * 14, False), ("ab" * 15, "ab" * 15, False),
    ("·" * 3 * 5, "x", False), ("ab\ncd", "ab", False), ("x y " * 8, "x", False), ("sí sí sí sí sí sí sí sí sí sí", "sí", False),
    ("Ωmega Ωmega Ωmega Ωmega Ωmega Ωmega Ωmega", "o", False), ("A" * 29 + "B", "x", False), ("abab" * 7 + "ab", "x", False),
]
CAP = [
    ("Valentín Gómez. . . . . . . . . . . .", "Valentín Gómez. . . . 9"), ("Idem" + "•" * 14, "Idem"), ("Idem" + "•" * 14, "Idem ... 7"),
    ("texto . . . . . . . . . . . . . .", "texto ."), ("texto", "texto"), ("... . . . . . . . . . .", "x"), ("a . . . . . . . . . . . .", "a"),
    ("texto" + "." * 9, "texto"), ("texto" + "." * 10, "texto"),
    ("hola mundo           ", "hola mundo"), ("hola mundo." + "=" * 12, "hola mundo . . . 44"), ("x" * 61 + " " + "." * 12, "x"),
    ("dos palabras" + "_" * 11 + "\n", "dos palabras____ 3"), ("", ""), ("- - -", "- - -"), ("ab—————————", "ab— — — 12 "),
]
WORDS = ["", "corto", "x" * 60, "x" * 61, "ñ" * 70, "😀" * 61]
BYTES = ["", "a" * 200, "a" * 201, "ñ" * 100, "ñ" * 101, "a" + "ñ" * 100, "€" * 67, "€" * 66 + "ab", "a" * 199 + "ñ", "😀" * 51]
TEXT = [  # (txt as it reaches the folds, pero)
    ("Núm. 1.º", "Núm. 1.%"), ("TOMO б. 1", "TOMO 6. 1"), ("TOMO б", "TOMO"), ("1б 2б б3 б.", ""), ("аб", ""), ("ТОМО", "Tomo"), ("ТОМО", "ТОМО"),
    ("ТОМО Tomo", "x"), ("Привет мир", "x"), ("Привет мир", ""), ("Привет mir", ""), ("Hola Тоmo", "TOMO"), ("Ωmega ΑΒΕ", "ABE"), ("ΑΒΕ", ""),
    ("一一 ー ─x ― ━ －", "-"), ("a" * 41, ""), ("a" * 40, ""), ("b" + "a" * 45 + "c", ""), ("x\n" * 3 + "y" * 41, ""),
    ("日本語 texto", "texto"), ("日本語", ""), ("  lead and tail  ", "lead and tail"), ("\tтест слово test", "тест"), ("ºª ºª", ""), ("ÀÉ àé", "ae"),
    ("ѕ ԁ м т н к", "s d m t h k"), ("Ѕ", "S"), ("РОМАН Роман", "РОМАН"),
]
FOLD = ["", "  A  b ", "ÀÉîõü", "Ǆ ǅ", "ﬁne", "1 2 3", "İstanbul", "ÁB", "x\x1cy\x1dz", "Σίσυφος ΑΣ", "Ⅻ ㎏ ﬃ"]
SEG = [("uno\ndos", "dos"), ("uno\ndos", ""), ("uno\n\n  \ndos tres\n", "dos tres"), ("  a\nb", "b"), ("a\nb", "zzz"), ("linea larga uno\ncorta\notra linea larga", "linea larga uno otra"), ("a\n b \nc", "b")]


def segment(txt, pero):
    segs = [(mm.start(), mm.group(0)) for mm in re.finditer(r'[^\n]+', txt) if mm.group(0).strip()]
    best = max(segs, key=lambda s: ns["cer"](s[1], pero)) if pero else segs[0]
    return [best[0], best[1], len(segs)]


def text_case(txt, pero):
    m = ns["REP"].search(txt)
    cut = txt[:m.start() + 40] if m else txt
    nd = sum(cut.count(c) for c in '一ー─―━－')
    d = cut.translate(ns["DASH"]) if nd else cut
    b, nb = ns["BE6"].subn('6', d)
    h, nh, nc = ns["homofold"](b, pero)
    return dict(txt=txt, pero=pero, rep=m.start() if m else None, cut=cut, dashes=nd, dashed=d, be6=b, nb=nb, fold=h, nh=nh, nc=nc,
                nonlatin=ns["nonlatin"](h))


out = dict(
    loop_reasons=[dict(q=q, p=p, cap=c, want=lg.loop_reasons(q, p, c)) for q, p, c in CASES],
    cap_trim=[dict(q=q, p=p, want=lg.cap_trim(q, p)) for q, p in CAP],
    trunc_word=[dict(w=w, want=lg.trunc_word(w)) for w in WORDS],
    cap_bytes=[dict(s=s, want=list(lg.cap_bytes(s))) for s in BYTES],
    text=[text_case(t, p) for t, p in TEXT],
    fold=[dict(s=s, want=ns["fold"](s)) for s in FOLD],
    segment=[dict(txt=t, pero=p, want=segment(t, p)) for t, p in SEG],
)
dst = REPO / "fixtures/bne/oracle/read_lines_guard_vectors.json"
dst.write_text(json.dumps(out, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
print(dst, {k: len(v) for k, v in out.items()})
