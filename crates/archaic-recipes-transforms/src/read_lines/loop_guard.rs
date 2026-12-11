//! `loop_guard.py`: the repetition-loop guard of the line reader, and the writer's 200-byte cap.
use super::{is_space, py_isalnum, strip};
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

const MAX_TOKEN: usize = 60;
const MAX_ALT_WORD: usize = 60;
const MAX_BYTES: usize = 200;
const LEADERS: &str = " .·•‧∙-\u{2013}\u{2014}_=,:;";

static ECHO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)output exactly one line|transcribe only the one|there is no (visible )?(text|lettering)|no text (is )?(visible|in the image)|the image (shows|contains|is)").unwrap()
});

/// Length without spaces and leader/rule characters.
fn ink(s: &str) -> usize {
    s.chars().filter(|c| !LEADERS.contains(*c)).count()
}

/// `RUN = ([^\W_])\1{4,}`: the runs of five or more of one letter or digit, whole runs, left to right.
fn runs(q: &[char]) -> Vec<(usize, usize)> {
    let (mut out, mut i) = (vec![], 0);
    while i < q.len() {
        let mut j = i + 1;
        while j < q.len() && q[j] == q[i] {
            j += 1;
        }
        if j - i >= 5 && py_isalnum(q[i]) {
            out.push((i, j));
        }
        i = j;
    }
    out
}

/// A run of >= 5 of the same letter or digit in Qwen's line is junk unless PERO's reading has the same run.
fn short_run(q: &str, p: &str) -> bool {
    let qc: Vec<char> = q.chars().collect();
    runs(&qc)
        .into_iter()
        .any(|(a, b)| !p.contains(&qc[a..b].iter().collect::<String>()))
}

/// `finditer((.{1,20}?)\1{4,})` with re.S: (start, unit length, total length), non-overlapping, the shortest unit first.
fn rep_matches(q: &[char]) -> Vec<(usize, usize, usize)> {
    let (mut out, mut i) = (vec![], 0);
    while i < q.len() {
        let mut hit = None;
        for k in 1..=20 {
            if i + 5 * k > q.len() {
                break;
            }
            let mut copies = 1;
            while i + (copies + 1) * k <= q.len()
                && q[i + copies * k..i + (copies + 1) * k] == q[i..i + k]
            {
                copies += 1;
            }
            if copies >= 5 {
                hit = Some((k, copies * k));
                break;
            }
        }
        match hit {
            Some((k, n)) => {
                out.push((i, k, n));
                i += n;
            }
            None => i += 1,
        }
    }
    out
}

fn repeat_loop(q: &str) -> bool {
    let qc: Vec<char> = q.chars().collect();
    rep_matches(&qc).into_iter().any(|(i, k, n)| {
        let unit = &qc[i..i + k];
        if k <= 3 && unit.iter().all(|c| !py_isalnum(*c)) {
            return false;
        }
        let distinct: HashSet<char> = unit.iter().copied().collect();
        let nonsp = distinct.iter().filter(|c| **c != ' ').count();
        (n >= 30 && nonsp >= 2) || (distinct.len() == 1 && n >= 60)
    })
}

/// The reasons a line's Qwen text counts as a loop, in the Python's order; empty when it is fine.
pub fn loop_reasons(qwen: &str, pero: &str, cap_hit: bool) -> Vec<&'static str> {
    let mut r = vec![];
    if qwen.split(is_space).any(|t| t.chars().count() > MAX_TOKEN) {
        r.push("token>60");
    }
    if repeat_loop(qwen) {
        r.push("repeat");
    }
    if ink(qwen) > 2 * ink(pero) + 20 {
        r.push("len>2xPERO+20");
    }
    if ECHO.is_match(qwen) {
        r.push("echo");
    }
    if short_run(qwen, pero) {
        r.push("short_run");
    }
    if cap_hit {
        r.push("cap_hit");
    }
    r
}

pub fn trunc_word(w: &str) -> String {
    w.chars().take(MAX_ALT_WORD).collect()
}

/// `(text cut at a character boundary to MAX_BYTES, whether it was cut)`.
pub fn cap_bytes(s: &str) -> (String, bool) {
    if s.len() <= MAX_BYTES {
        return (s.into(), false);
    }
    let mut n = MAX_BYTES;
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    (s[..n].into(), true)
}

fn is_lead_tail(c: char) -> bool {
    is_space(c) || ".·•‧∙-\u{2013}\u{2014}_=,:;".contains(c)
}

/// `LEAD_TAIL.search(s).start()`: where the trailing run of space and leader characters begins (char index).
pub fn lead_tail_start(s: &str) -> Option<usize> {
    let cs: Vec<char> = s.chars().collect();
    let n = cs.iter().rev().take_while(|c| is_lead_tail(**c)).count();
    (n > 0).then(|| cs.len() - n)
}

/// A cap-hit line whose Qwen reading is real content followed by a runaway leader keeps Qwen's content and takes the rest from PERO.
pub fn cap_trim(qwen: &str, pero: &str) -> Option<String> {
    let start = lead_tail_start(qwen)?;
    let tail: Vec<char> = qwen.chars().skip(start).collect();
    if tail.iter().filter(|c| !is_space(**c)).count() < 10 {
        return None;
    }
    let content: String = qwen.chars().take(start).collect();
    let cc: Vec<char> = content.chars().collect();
    // [^\W_]{2,}
    if strip(&content).is_empty() || !cc.windows(2).any(|w| py_isalnum(w[0]) && py_isalnum(w[1])) {
        return None;
    }
    if !loop_reasons(&content, pero, false).is_empty() {
        return None;
    }
    // (?:[.·•‧∙\-\u{2013}\u{2014}_=]\s*){3,}: the leftmost start of three leader characters, each followed by optional space
    let pc: Vec<char> = pero.chars().collect();
    let lead = |c: char| ".·•‧∙-\u{2013}\u{2014}_=".contains(c);
    let pm = (0..pc.len()).find(|&i| {
        let (mut j, mut n) = (i, 0);
        while j < pc.len() && lead(pc[j]) {
            j += 1;
            while j < pc.len() && is_space(pc[j]) {
                j += 1;
            }
            n += 1;
        }
        n >= 3
    });
    let tailtxt: String = match pm {
        Some(i) => pc[i..].iter().collect(),
        None => tail.iter().take(3).collect(),
    };
    Some(
        format!("{content}{tailtxt}")
            .trim_end_matches(is_space)
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn vectors() -> Value {
        serde_json::from_str(&archaic_recipes_testkit::read(
            "oracle/read_lines_guard_vectors.json",
        ))
        .unwrap()
    }

    #[test]
    fn loop_reasons_match_python() {
        for c in vectors()["loop_reasons"].as_array().unwrap() {
            let (q, p) = (c["q"].as_str().unwrap(), c["p"].as_str().unwrap());
            let got = loop_reasons(q, p, c["cap"].as_bool().unwrap());
            assert_eq!(serde_json::json!(got), c["want"], "{q:?} / {p:?}");
        }
    }

    #[test]
    fn cap_trim_matches_python() {
        for c in vectors()["cap_trim"].as_array().unwrap() {
            let (q, p) = (c["q"].as_str().unwrap(), c["p"].as_str().unwrap());
            assert_eq!(
                serde_json::json!(cap_trim(q, p)),
                c["want"],
                "{q:?} / {p:?}"
            );
        }
    }

    #[test]
    fn trunc_and_byte_cap_match_python() {
        for c in vectors()["trunc_word"].as_array().unwrap() {
            assert_eq!(
                trunc_word(c["w"].as_str().unwrap()),
                c["want"].as_str().unwrap()
            );
        }
        for c in vectors()["cap_bytes"].as_array().unwrap() {
            let (s, cut) = cap_bytes(c["s"].as_str().unwrap());
            assert_eq!(serde_json::json!([s, cut]), c["want"]);
        }
    }
}
