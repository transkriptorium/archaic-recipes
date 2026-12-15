# /// script
# requires-python = ">=3.10"
# dependencies = ["numpy", "scipy", "numba"]
# ///
"""Records pero-ocr's own `align_text` and `get_line_confidence` on synthetic top-k matrices, for `tests/align_parity.rs`.

Usage: uv run align_parity.py <pero-ocr source dir (0.7.0)> > align_parity.json

Each case is a random CTC-like matrix for a random text, pruned to the v2 wire form (top k per frame, blank always kept, q = round(-ln p * 16)
capped at 255). pero runs on the dense matrix those bytes stand for (a pruned class at the u8 floor 255/16), so both sides see the same numbers.
"""
import json, sys
import numpy as np

sys.path.insert(0, sys.argv[1])
from pero_ocr.core.force_alignment import align_text
from pero_ocr.core.confidence_estimation import get_line_confidence

rng = np.random.default_rng(20261215)
C, K = 24, 3  # 23 characters and the blank (last)
BLANK = C - 1
cases = []
for n in range(60):
    L = int(rng.integers(1, 25))
    # repeated letters and a space now and then
    labels = [int(rng.integers(0, 4)) if rng.random() < 0.3 else int(rng.integers(0, BLANK)) for _ in range(L)]
    T = 2 * L + 1 + int(rng.integers(0, 3 * L + 3))
    logits = rng.normal(0, 1.5, (T, C))
    logits[:, BLANK] += 3.0
    # spikes: each label at increasing frames, sometimes flat (ties in the quantised matrix)
    pos = np.sort(rng.choice(T, size=min(L, T), replace=False))
    for i, t in enumerate(pos):
        logits[t, labels[i]] += 6.0 + rng.normal(0, 1)
    if n % 7 == 0:
        logits[:, :] = np.round(logits)  # coarse values: many ties
    lp = logits - np.log(np.exp(logits).sum(axis=1, keepdims=True))
    q = np.minimum(255, np.round(-lp * 16)).astype(int)
    idx = np.argsort(q, axis=1, kind="stable")[:, :K]
    for t in range(T):
        if BLANK not in idx[t]:
            idx[t, K - 1] = BLANK
    dense = np.full((T, C), 255 / 16.0)
    for t in range(T):
        dense[t, idx[t]] = q[t, idx[t]] / 16.0
    try:
        peaks = align_text(dense, np.array(labels), BLANK)
    except ValueError:
        peaks = None

    class Line:  # get_line_confidence reads only logits.shape
        pass

    line = Line()
    line.logits = np.zeros((T + 1 if T == L else T, C))
    conf = None if peaks is None else get_line_confidence(line, np.array(labels), peaks, -dense).tolist()
    cases.append(dict(classes=C, k=K, labels=labels, idx=idx.flatten().tolist(),
                      lp=[int(q[t, c]) for t in range(T) for c in idx[t]],
                      peaks=None if peaks is None else peaks.tolist(), conf=conf))
# one that cannot fit: three different letters, two frames
cases.append(dict(classes=C, k=K, labels=[1, 2, 3], idx=[1, 2, BLANK, 2, 3, BLANK], lp=[0, 40, 50, 0, 40, 50], peaks=None, conf=None))
json.dump(cases, sys.stdout)
