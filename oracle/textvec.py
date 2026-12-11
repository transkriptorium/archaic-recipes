#!/usr/bin/env -S uv run --python 3.13 --script
# /// script
# requires-python = ">=3.13"
# ///
"""difflib and unicodedata oracle for the text module of archaic-recipes-transforms (CPU only, run locally).

  uv run oracle/textvec.py     # writes fixtures/bne/oracle/text_vectors.json (Python 3.13, Unicode 15.1)

ratio: SequenceMatcher(a=, b=, autojunk=False).ratio() on character strings.
opcodes: get_opcodes() on word lists (the word alignment of the line pass).
chars: unicodedata.category and name(c, '') for every character of the recorded answers and the Latin blocks.
"""
import difflib, glob, json, pathlib, random, unicodedata

ROOT = pathlib.Path(__file__).resolve().parent.parent / "fixtures/bne"
rng = random.Random(7)


def noisy(s):
    s = list(s)
    for _ in range(rng.randint(0, 4)):
        k = rng.randint(0, 2)
        if k == 0 and s:
            del s[rng.randrange(len(s))]
        elif k == 1:
            s.insert(rng.randint(0, len(s)), rng.choice("aeos .,"))
        elif s:
            s[rng.randrange(len(s))] = rng.choice("aeos .,")
    return "".join(s)


answers = []
for f in sorted(glob.glob(str(ROOT / "recorded/*.model_calls.json"))):
    for c in json.load(open(f)):
        for ch in c["response"]["choices"]:
            answers.append(ch["message"]["content"] or "")
lines = [l for a in answers for l in a.splitlines() if l.strip()]

pairs = [["", ""], ["", "abc"], ["abc", ""], ["aaaa", "aa"], ["abab", "baba"], ["aaaabbbb", "bbbbaaaa"]]
for _ in range(90):
    n = rng.randint(1, 12)
    pairs.append(["".join(rng.choice("ab c") for _ in range(n)), "".join(rng.choice("ab c") for _ in range(rng.randint(0, 12)))])
for _ in range(104):
    l = rng.choice(lines)
    pairs.append([l, noisy(l)])
pairs = [[a, b, difflib.SequenceMatcher(a=a, b=b, autojunk=False).ratio()] for a, b in pairs]

ops = []
for _ in range(60):
    w = rng.choice(lines).split()[:14] or ["x"]
    v = noisy(" ".join(w)).split() if rng.random() < .7 else [rng.choice(w) for _ in range(rng.randint(0, 8))]
    sm = difflib.SequenceMatcher(a=w, b=v, autojunk=False)
    ops.append({"a": w, "b": v, "ops": [list(o) for o in sm.get_opcodes()]})

chars = set("".join(answers)) | {chr(c) for c in range(0x250)} | {chr(c) for c in range(0x1E00, 0x1F00)}
chars = {c: [unicodedata.category(c), unicodedata.name(c, "")] for c in sorted(chars)}

json.dump({"unidata": unicodedata.unidata_version, "ratio": pairs, "opcodes": ops, "chars": chars},
          open(ROOT / "oracle/text_vectors.json", "w"), ensure_ascii=False, separators=(",", ":"))
print(len(pairs), len(ops), len(chars), unicodedata.unidata_version)
