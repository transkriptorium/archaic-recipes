#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# ///
"""A decode-only slice of the Qwen3-VL tokenizer for the recorded e2e (CPU only, run locally).

  uv run oracle/min_tokenizer.py /path/to/Qwen3-VL-8B-Instruct/tokenizer.json

Writes fixtures/bne/tokenizer.min.json: the model's tokenizer.json with the BPE vocabulary cut to the token ids the recorded answers use
(`fixtures/bne/recorded/*.model_calls.json`), no merges, same decoder. `decode` only needs the id-to-token table and the byte-level decoder,
so it gives the pieces the full tokenizer gives for those ids (tests/tokenizer.rs checks them against the recorded pieces). Encoding with it
is meaningless. The full file (11 MB) is not committed.

The added (special) tokens are not kept: the tokenizers crate renumbers them after the model's vocabulary, which is only 2448 entries here.
The one special id the answers use (the end-of-turn token) becomes an ordinary vocabulary entry with an empty string, which decodes to
nothing, as `skip_special_tokens` drops the special token.
"""
import glob, json, pathlib, sys

REPO = pathlib.Path(__file__).resolve().parent.parent
used = set()
for f in glob.glob(str(REPO / "fixtures/bne/recorded/*.model_calls.json")):
    for call in json.load(open(f)):
        for t in call["response"]["choices"][0]["logprobs"]["content"]:
            used.add(int(t["token"].split(":", 1)[1]))
tok = json.load(open(sys.argv[1], encoding="utf-8"))
vocab = {t: i for t, i in tok["model"]["vocab"].items() if i in used}
special = [a["id"] for a in tok["added_tokens"] if a["id"] in used]
assert len(special) <= 1, special  # one empty-string entry only
for i in special:
    vocab[""] = i
tok["model"]["vocab"] = vocab
tok["added_tokens"] = []
tok["model"]["merges"] = []
dst = REPO / "fixtures/bne/tokenizer.min.json"
dst.write_text(json.dumps(tok, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
print(dst, len(used), "ids used,", len(vocab), "in the slice,", dst.stat().st_size, "bytes")
