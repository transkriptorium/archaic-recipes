//! CTC forced alignment on PERO's v2 recognition matrix (`docs/PERO_V2.md`): the best path of a known text through the frames, PERO's peak frame per
//! character (`pero_ocr.core.force_alignment.align_text`, same tie-breaking) and its confidence (`get_line_confidence`), plus full frame spans per
//! character for word boxes that cover the whole word.

/// The negative log-probability a class outside a frame's top k reads as: the u8 floor, `255 / 16`.
pub const FLOOR: f64 = 255.0 / 16.0;

/// One line's pruned matrix (`Logits::matrix`): `frames * k` class indices and quantised `-ln p * 16`, frame-major.
#[derive(Clone, Copy, Debug)]
pub struct Matrix<'a> {
    pub idx: &'a [u16],
    pub lp: &'a [u8],
    pub k: usize,
}

impl Matrix<'_> {
    pub fn frames(&self) -> usize {
        self.idx.len().checked_div(self.k).unwrap_or(0)
    }

    /// `-ln p` of class `c` at frame `t`; `None` (a character outside the alphabet) and a pruned class read as `FLOOR`.
    pub fn nlp(&self, t: usize, c: Option<u16>) -> f64 {
        let row = t * self.k..(t + 1) * self.k;
        c.and_then(|c| self.idx[row.clone()].iter().position(|&i| i == c))
            .map_or(FLOOR, |i| f64::from(self.lp[row.start + i]) / 16.0)
    }

    /// The frame's best `-ln p` over all classes.
    fn best(&self, t: usize) -> f64 {
        self.lp[t * self.k..(t + 1) * self.k]
            .iter()
            .map(|&q| f64::from(q) / 16.0)
            .fold(FLOOR, f64::min)
    }
}

/// The Viterbi path of `labels` (`None` = outside the alphabet; two of them in a row are not a repeat, they need no blank between) through the 2L+1 blank-interleaved states: the state of every frame (`2i+1` is
/// character `i`, even states are blanks). Moves: stay, advance, and skip the blank between two different symbols. Ties go as in PERO (the lowest
/// predecessor state, then the second-to-last final state). `None` when the text is empty or cannot fit the frames.
pub fn viterbi(m: &Matrix, labels: &[Option<u16>], blank: u16) -> Option<Vec<usize>> {
    let (n, t_n) = (2 * labels.len() + 1, m.frames());
    if labels.is_empty() || t_n == 0 {
        return None;
    }
    let cost = |t: usize, s: usize| {
        m.nlp(
            t,
            if s % 2 == 1 {
                labels[s / 2]
            } else {
                Some(blank)
            },
        )
    };
    let mut cur = vec![f64::INFINITY; n];
    cur[0] = cost(0, 0);
    cur[1] = cost(0, 1);
    let mut bp = vec![0u32; t_n * n];
    let mut next = vec![f64::INFINITY; n];
    for t in 1..t_n {
        for i in 0..n {
            let c = cost(t, i);
            // two characters outside the alphabet have no class, so they are never a repeat
            let skip = i >= 3
                && i % 2 == 1
                && (labels[i / 2].is_none() || labels[i / 2 - 1] != labels[i / 2]);
            let from = if skip { i - 2 } else { i.saturating_sub(1) };
            let (mut best, mut arg) = (f64::INFINITY, 0);
            for (j, &prev) in cur.iter().enumerate().take(i + 1).skip(from) {
                if prev + c < best {
                    (best, arg) = (prev + c, j);
                }
            }
            next[i] = best;
            bp[t * n + i] = arg as u32;
        }
        std::mem::swap(&mut cur, &mut next);
    }
    let last = if cur[n - 1] < cur[n - 2] {
        n - 1
    } else {
        n - 2
    };
    if cur[last].is_infinite() {
        return None;
    }
    let mut path = vec![last; t_n];
    for t in (1..t_n).rev() {
        path[t - 1] = bp[t * n + path[t]] as usize;
    }
    Some(path)
}

/// PERO's `align_text`: per character the frame of its path segment where the frame's best class is likeliest (the first on ties).
pub fn peaks(m: &Matrix, path: &[usize], chars: usize) -> Vec<usize> {
    let mut out = vec![usize::MAX; chars];
    for (t, &s) in path.iter().enumerate() {
        if s % 2 == 1 {
            let i = s / 2;
            if out[i] == usize::MAX || m.best(t) < m.best(out[i]) {
                out[i] = t;
            }
        }
    }
    out
}

/// PERO's `get_line_confidence` per character: its probability at its peak minus the likeliest other non-blank class (not it, not its
/// neighbours) between the midpoints to the next peaks, floored at 0. `classes` is the alphabet size, blank included (the last).
pub fn confidences(
    m: &Matrix,
    labels: &[Option<u16>],
    peaks: &[usize],
    classes: usize,
) -> Vec<f64> {
    let blank = classes as u16 - 1;
    let mut last = 0;
    (0..labels.len())
        .map(|i| {
            let near: Vec<u16> = [i.checked_sub(1).and_then(|j| labels[j]), labels[i]]
                .into_iter()
                .chain([labels.get(i + 1).copied().flatten()])
                .flatten()
                .collect();
            let next =
                ((peaks[i] + 1 + peaks.get(i + 1).copied().unwrap_or(1000)) / 2).min(m.frames());
            let mut other = 0f64;
            for t in last..next {
                let row = &m.idx[t * m.k..(t + 1) * m.k];
                let mut covered: Vec<u16> = row.iter().copied().filter(|&c| c != blank).collect();
                for (j, &c) in row.iter().enumerate() {
                    if c != blank && !near.contains(&c) {
                        other = other.max((-f64::from(m.lp[t * m.k + j]) / 16.0).exp());
                    }
                }
                covered.extend(near.iter().filter(|&&c| c != blank && !row.contains(&c)));
                covered.sort_unstable();
                covered.dedup();
                // a pruned, unmasked non-blank class reads as the floor
                if covered.len() < classes - 1 {
                    other = other.max((-FLOOR).exp());
                }
            }
            last = next;
            ((-m.nlp(peaks[i], labels[i])).exp() - other).max(0.0)
        })
        .collect()
}

/// Per character its frame span `[start, end)`: a character owns its own frames and the blanks up to the next character, except that the blank
/// run after a word's last character, and before a word's first, is split at its midpoint (the odd frame goes to a word's last letter, not to its first), so a word span covers
/// its letters' tails and not the gap; a long run (a word before a wide gap) gives the letter at most half a mean character (the text's frames
/// from its first character to its last, over its characters, rounded). Words are separated by `' '`.
pub fn spans(path: &[usize], text: &[char]) -> Vec<(usize, usize)> {
    let n = text.len();
    let mut own = vec![(usize::MAX, 0); n];
    for (t, &s) in path.iter().enumerate() {
        if s % 2 == 1 {
            let o = &mut own[s / 2];
            o.0 = o.0.min(t);
            o.1 = t + 1;
        }
    }
    let space = |i: usize| text[i] == ' ';
    let cap = match n {
        0 => 0,
        _ => ((own[n - 1].1 - own[0].0) as f64 / n as f64 / 2.0)
            .round()
            .max(1.0) as usize,
    };
    let ext = |run: usize| run.div_ceil(2).min(cap);
    let mut out = own.clone();
    for i in 0..n {
        if space(i) {
            continue;
        }
        if i == 0 || space(i - 1) {
            let gap_start = if i == 0 { 0 } else { own[i - 1].1 };
            // the run before a word: the letter takes the floor half, so an odd run's middle frame is never claimed from both sides
            out[i].0 = own[i].0 - ((own[i].0 - gap_start) / 2).min(cap);
        }
        out[i].1 = if i + 1 == n || space(i + 1) {
            let gap_end = if i + 1 == n { path.len() } else { own[i + 1].0 };
            own[i].1 + ext(gap_end - own[i].1)
        } else {
            own[i + 1].0
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: u16 = 4; // classes a b c ' ' and the blank
    const A: u16 = 0;
    const BB: u16 = 1;
    const C: u16 = 2;
    const SP: u16 = 3;

    /// One spike per frame: the class at p 1 (q 0), the runner-up at q 80; a blank frame's runner-up is `a`.
    fn spiky(frames: &[u16]) -> (Vec<u16>, Vec<u8>) {
        let idx = frames
            .iter()
            .flat_map(|&c| [c, if c == B { A } else { B }])
            .collect();
        let lp = frames.iter().flat_map(|_| [0, 80]).collect();
        (idx, lp)
    }

    fn run(frames: &[u16], labels: &[Option<u16>]) -> Option<(Vec<usize>, Vec<usize>)> {
        let (idx, lp) = spiky(frames);
        let m = Matrix {
            idx: &idx,
            lp: &lp,
            k: 2,
        };
        let path = viterbi(&m, labels, B)?;
        let p = peaks(&m, &path, labels.len());
        Some((path, p))
    }

    #[test]
    fn a_known_path() {
        let (path, p) = run(&[B, A, A, B, BB, B, C], &[Some(A), Some(BB), Some(C)]).unwrap();
        assert_eq!(path, [0, 1, 1, 2, 3, 4, 5]);
        assert_eq!(p, [1, 4, 6]);
    }

    #[test]
    fn repeated_letters_need_a_blank_between() {
        let aa = [Some(A), Some(A)];
        assert_eq!(run(&[A, A], &aa), None);
        assert_eq!(run(&[A, B, A], &aa).unwrap().1, [0, 2]);
    }

    #[test]
    fn a_blank_is_skipped_between_different_letters() {
        assert_eq!(run(&[A, BB], &[Some(A), Some(BB)]).unwrap().0, [1, 3]);
    }

    #[test]
    fn a_char_outside_the_alphabet_takes_frames_at_the_floor() {
        let m = run(&[A, B, C, B, BB], &[Some(A), None, Some(BB)]).unwrap();
        // it sits where the blank is unlikeliest (frame 2, the unknown `c`)
        assert_eq!(m.1, [0, 2, 4]);
        // its cost is the floor everywhere, so it takes one frame
        assert_eq!(m.0.iter().filter(|&&s| s == 3).count(), 1);
    }

    #[test]
    fn two_unknown_chars_in_a_row_need_no_blank_between() {
        assert_eq!(run(&[C, C], &[None, None]).unwrap().0, [1, 3]);
    }

    #[test]
    fn spans_split_the_blank_runs_around_a_word() {
        let text: Vec<char> = "ab c".chars().collect();
        let f = [B, B, A, B, BB, B, B, B, SP, B, B, C, B, B];
        let (path, _) = run(&f, &[Some(A), Some(BB), Some(SP), Some(C)]).unwrap();
        // half a mean character is one frame here, so `b` takes one of the three blanks after it
        assert_eq!(spans(&path, &text), [(1, 4), (4, 6), (8, 9), (10, 13)]);
    }

    #[test]
    fn a_wide_gap_gives_a_word_at_most_half_a_character() {
        // `ab` (two frames a letter) then ten blanks: half a mean character is one frame
        let mut f = vec![B, B, A, A, B, BB, BB];
        f.extend([B; 10]);
        let (path, _) = run(&f, &[Some(A), Some(BB)]).unwrap();
        assert_eq!(spans(&path, &['a', 'b']), [(1, 5), (5, 8)]);
    }

    #[test]
    fn an_odd_run_before_a_word_gives_its_first_letter_the_floor_half() {
        // `a` owns frames 3..7 (half a mean character is two frames); three blanks before it give it one
        let (path, _) = run(&[B, B, B, A, A, A, A, B], &[Some(A)]).unwrap();
        assert_eq!(spans(&path, &['a']), [(2, 8)]);
    }

    #[test]
    fn confidence_is_the_margin_over_the_runner_up() {
        let (idx, lp) = spiky(&[B, A, B]);
        let m = Matrix {
            idx: &idx,
            lp: &lp,
            k: 2,
        };
        let c = confidences(&m, &[Some(A)], &[1], 5);
        // p(a) 1 at its peak; others: the floor (the runner-up of the blank frames is `a`, masked)
        assert!((c[0] - (1.0 - (-FLOOR).exp())).abs() < 1e-12, "{c:?}");
    }
}
