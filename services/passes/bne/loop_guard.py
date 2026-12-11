# source: archAIc printed-docs pipeline, runners/bne/loop_guard.py (rev 10e62efad8d085015b6aedbd1046fae564d40895), copied verbatim
"""Qwen repetition-loop guard (a remote host LMDB key incident, 16 Nov). A line's Qwen text is a loop when ANY of:
  - a token (whitespace-separated word) is longer than 60 characters;
  - repeat_loop(): a 1-20 char unit x5 covering >= 30 chars with >= 2 distinct non-space chars, or one char x60; short punctuation units exempt;
  - ink(qwen) > 2 * ink(pero) + 20, ink = length without spaces and leader/rule characters ( . · • - — _ = , : ; );
  - short_run: >= 5 of the same letter/digit in a row that PERO's reading does not also have;
  - echo: Qwen answered about the task instead of reading ('output exactly one line', 'There is no text in the image', ...);
  - generation hit the token cap (passed in by the caller).
Such a line falls back to PERO's text (loop_fallback); Qwen's words are kept as <ALTERNATIVE PURPOSE="qwen WC=..."> truncated to 60 chars each.
Writer guard: no ALTO CONTENT / ALTERNATIVE text may exceed 200 UTF-8 bytes (cut at a character boundary)."""
import re
REP_SUB = re.compile(r'(.{1,20}?)\1{4,}', re.S)
MAX_TOKEN = 60; MAX_ALT_WORD = 60; MAX_BYTES = 200


LEADERS = set(' .·•‧∙-–—_=,:;')
ECHO = re.compile(r'output exactly one line|transcribe only the one|there is no (visible )?(text|lettering)|no text (is )?(visible|in the image)|the image (shows|contains|is)', re.I)


def ink(s):
    """length without spaces and leader/rule characters (dot leaders and rules may legitimately be longer in Qwen's reading than in PERO's)"""
    return sum(1 for c in s or '' if c not in LEADERS)


RUN = re.compile(r'([^\W_])\1{4,}')


def short_run(q, p):
    """a run of >= 5 of the same letter or digit in Qwen's line ('PPPPPPP', '1000000000') is junk unless PERO's reading has the same run"""
    for m in RUN.finditer(q):
        if m.group(0) not in (p or ''): return True
    return False


def repeat_loop(q):
    """a 1-20 char unit repeated >= 5 times consecutively counts as a loop only if the run covers >= 30 chars and the unit has >= 2 distinct
    non-space chars, or the unit is one char repeated >= 60 times. Units of <= 3 chars made only of punctuation/space (dot leaders '.....',
    rules '— — —', '= = =') are exempt here (the token-length and cap rules still apply)."""
    for m in REP_SUB.finditer(q):
        unit, run = m.group(1), m.group(0)
        if len(unit) <= 3 and all(not c.isalnum() for c in unit): continue
        nonsp = set(unit) - {' '}
        if (len(run) >= 30 and len(nonsp) >= 2) or (len(set(unit)) == 1 and len(run) >= 60): return True
    return False


LEAD_TAIL = re.compile(r'[\s.·•‧∙\-–—_=,:;]+$')


def cap_trim(qwen, pero):
    """PROPOSED (not active until approved). A cap-hit line whose Qwen reading is real content followed by a RUNAWAY leader (>= 10 leader
    chars at the end: 'Valentín Gómez. . . . …', 'Idem••••…') keeps Qwen's content, and takes the rest of the line from PERO: PERO's text
    from its first leader run (>= 3 leader chars) to the end, so a trailing value PERO read ('San Nicolás. . . . 9') is not lost.
    If PERO has no leader run, the leader is cut to 3 chars. Returns None (-> PERO fallback) when there is no runaway leader, no content
    word of >= 2 letters/digits, or the content itself trips a loop rule."""
    m = LEAD_TAIL.search(qwen or '')
    if not m or sum(1 for c in m.group(0) if not c.isspace()) < 10: return None
    content = (qwen or '')[:m.start()]
    if not content.strip() or not re.search(r'[^\W_]{2,}', content): return None
    if loop_reasons(content, pero): return None
    pm = re.search(r'(?:[.·•‧∙\-–—_=]\s*){3,}', pero or '')
    return (content + (pero[pm.start():] if pm else m.group(0)[:3])).rstrip()


def loop_reasons(qwen, pero, cap_hit=False):
    q = qwen or ''; p = pero or ''; r = []
    if any(len(t) > MAX_TOKEN for t in q.split()): r.append('token>60')
    if repeat_loop(q): r.append('repeat')
    if ink(q) > 2 * ink(p) + 20: r.append('len>2xPERO+20')
    if ECHO.search(q): r.append('echo')
    if short_run(q, p): r.append('short_run')
    if cap_hit: r.append('cap_hit')
    return r


def trunc_word(w, n=MAX_ALT_WORD):
    return w if len(w) <= n else w[:n]


def cap_bytes(s, n=MAX_BYTES):
    b = (s or '').encode('utf-8')
    if len(b) <= n: return s, False
    return b[:n].decode('utf-8', 'ignore'), True
