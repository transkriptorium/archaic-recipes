#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# ///
"""Python oracle for the decision tables of the abbr transform (CPU only, run locally).

  uv run oracle/abbr_vectors.py     # writes fixtures/bne/oracle/abbr_vectors.json

abbr_pass.py cannot be imported (it needs vLLM and reads the environment), so `fold`, the standard-abbreviation lookup and the gender check
are lifted from its source by AST. Each case holds the input and what the Python returns for it.
"""
import ast, itertools, json, pathlib, re, unicodedata

REPO = pathlib.Path(__file__).resolve().parent.parent
src = (REPO / "services/passes/bne/abbr_pass.py").read_text(encoding="utf-8")
WANT = {"fold", "FEM", "MAS", "AMBIG", "FEMCUE", "STD", "STD_CI", "std_lookup", "LADY", "gender_adjust"}
keep = []
for n in ast.parse(src).body:
    names = [t.id for t in n.targets if isinstance(t, ast.Name)] if isinstance(n, ast.Assign) else [n.name] if isinstance(n, ast.FunctionDef) else []
    if WANT & set(names):
        keep.append(n)
ns = {"re": re, "unicodedata": unicodedata}
exec(compile(ast.Module(keep, []), "abbr_helpers", "exec"), ns)

std = [{"ab": ab, "want": ns["std_lookup"](ab)} for ab in sorted(set(ns["STD"]) | {k.upper() for k in ns["STD"]} | {k.capitalize() for k in ns["STD"]} | {"x.", "Vd.", "NÚM.", "gr", "Gr"})]
CANDS = [[], [["Don", 0.99]], [["Doña", 0.6], ["Don", 0.5]], [["don", 1.0]], [["Doña", 0.9]], [["Don", 0.7], ["Doña", 0.8], ["otro", 0.2]], [["doña", 0.4]]]
gender = []
for ab, nxt, ctx, c in itertools.product(["D.", "Dª", "D.ª", "Da.", "d.", "Dn.", "Sr."], ["Juana", "Juan", "Trinidad", "Pérez", "", "Jua-", "Rosa", "ROSA", "Sofía", "Cruz", "xyz¬"],
                                         ["", "la viuda de Pérez", "hija de"], CANDS):
    cands = json.loads(json.dumps(c))
    out, tag = ns["gender_adjust"](ab, nxt, ctx, cands)
    gender.append({"ab": ab, "nxt": nxt, "ctx": ctx, "cands": c, "want": out, "tag": tag})
dst = REPO / "fixtures/bne/oracle/abbr_vectors.json"
dst.write_text(json.dumps({"std": std, "gender": gender}, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
print(dst, len(std), len(gender), dst.stat().st_size, "bytes")
