# source: archAIc printed-docs pipeline, runners/bne/word_conf.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""Per-word confidence for generated / rescored text (18 Nov, descriptions for gd-main search spots).
word = a maximal run of non-whitespace with leading/trailing punctuation (Unicode category P*) stripped; words that are only punctuation are
dropped. Offsets are Unicode code-point offsets into the text, end exclusive. wc = min over the tokens overlapping the word of exp(logprob),
rounded to 3 decimals (the same rule as D4 / abbr_pass).
token_spans(tok, ids): code-point span of every token in tok.decode(ids). Byte-level BPE can split one character over several tokens: a token
whose prefix decode ends inside a character contributes no characters of its own; its logprob is carried to the next token that completes the
character, so every logprob lands on the characters it helped produce.
words_wc(text, ids, lps, tok, offset=0) -> [[start, end, wc]] for `text`, which must equal decode(ids)[offset:offset+len(text)] (else ValueError)."""
import math, re, unicodedata

_WS = re.compile(r'\S+')


def _is_p(c): return unicodedata.category(c).startswith('P')


def word_spans(text):
    out = []
    for m in _WS.finditer(text):
        s, e = m.start(), m.end()
        while s < e and _is_p(text[s]): s += 1
        while e > s and _is_p(text[e - 1]): e -= 1
        if e > s: out.append((s, e))
    return out


def token_spans(tok, ids):
    """[(start, end, [token indices])] over decode(ids); tokens ending mid-character are merged into the next span"""
    spans = []; pending = []; prev_len = 0
    for n in range(len(ids)):
        cur = tok.decode(ids[:n + 1], skip_special_tokens=True)
        clean = cur.rstrip('�') if n + 1 < len(ids) else cur   # an incomplete trailing character decodes to U+FFFD until completed
        pending.append(n)
        if len(clean) > prev_len:
            spans.append((prev_len, len(clean), pending)); pending = []; prev_len = len(clean)
    if pending and spans: spans[-1] = (spans[-1][0], spans[-1][1], spans[-1][2] + pending)
    return spans


def words_wc(text, ids, lps, tok, offset=0):
    full = tok.decode(ids, skip_special_tokens=True)
    if full[offset:offset + len(text)] != text: raise ValueError('text is not the decoded token stream at the given offset')
    spans = token_spans(tok, ids); out = []
    for s, e in word_spans(text):
        a, b = s + offset, e + offset
        v = [lps[i] for s0, e0, idx in spans if s0 < b and e0 > a for i in idx if lps[i] is not None]
        out.append([s, e, round(min(math.exp(x) for x in v), 3) if v else None])
    return out
