//! Text primitives of the Python passes: `difflib.SequenceMatcher(autojunk=False)` and `unicodedata`.
use std::collections::HashMap;
use std::hash::Hash;
use unicode_general_category::{GeneralCategory as G, get_general_category};

/// `SequenceMatcher(a=, b=, autojunk=False).get_matching_blocks()` without the final `(la, lb, 0)` sentinel.
/// With no junk and no popular elements the junk-extension steps of `find_longest_match` never fire, so they are omitted.
pub fn matching_blocks<T: Eq + Hash>(a: &[T], b: &[T]) -> Vec<(usize, usize, usize)> {
    let mut b2j: HashMap<&T, Vec<usize>> = HashMap::new();
    for (j, x) in b.iter().enumerate() {
        b2j.entry(x).or_default().push(j);
    }
    // Longest block in a[alo..ahi] x b[blo..bhi]; the earliest in a, then the earliest in b, on ties.
    let longest = |alo: usize, ahi: usize, blo: usize, bhi: usize| {
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0);
        let mut j2len: HashMap<usize, usize> = HashMap::new();
        for (i, x) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut new: HashMap<usize, usize> = HashMap::new();
            for &j in b2j.get(x).map_or(&[][..], |v| v) {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = if j > 0 {
                    j2len.get(&(j - 1)).copied().unwrap_or(0)
                } else {
                    0
                } + 1;
                new.insert(j, k);
                if k > bestsize {
                    (besti, bestj, bestsize) = (i + 1 - k, j + 1 - k, k);
                }
            }
            j2len = new;
        }
        (besti, bestj, bestsize)
    };
    let (mut queue, mut blocks) = (vec![(0, a.len(), 0, b.len())], vec![]);
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest(alo, ahi, blo, bhi);
        if k > 0 {
            blocks.push((i, j, k));
            if alo < i && blo < j {
                queue.push((alo, i, blo, j));
            }
            if i + k < ahi && j + k < bhi {
                queue.push((i + k, ahi, j + k, bhi));
            }
        }
    }
    blocks.sort_unstable();
    let mut out: Vec<(usize, usize, usize)> = vec![];
    for (i, j, k) in blocks {
        match out.last_mut() {
            Some(l) if l.0 + l.2 == i && l.1 + l.2 == j => l.2 += k,
            _ => out.push((i, j, k)),
        }
    }
    out
}

/// `SequenceMatcher.get_opcodes()`: `(tag, i1, i2, j1, j2)` with tag one of equal, replace, delete, insert.
pub fn opcodes<T: Eq + Hash>(a: &[T], b: &[T]) -> Vec<(&'static str, usize, usize, usize, usize)> {
    let (mut i, mut j, mut out) = (0, 0, vec![]);
    for (ai, bj, size) in matching_blocks(a, b)
        .into_iter()
        .chain([(a.len(), b.len(), 0)])
    {
        let tag = match (i < ai, j < bj) {
            (true, true) => "replace",
            (true, false) => "delete",
            (false, true) => "insert",
            _ => "",
        };
        if !tag.is_empty() {
            out.push((tag, i, ai, j, bj));
        }
        (i, j) = (ai + size, bj + size);
        if size > 0 {
            out.push(("equal", ai, i, bj, j));
        }
    }
    out
}

/// `SequenceMatcher(a=a, b=b, autojunk=False).ratio()` over characters.
pub fn ratio(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    let matches: usize = matching_blocks(&a, &b).iter().map(|x| x.2).sum();
    2.0 * matches as f64 / total as f64
}

/// `unicodedata.category`. Python 3.13 carries Unicode 15.1.0, the crate a newer version (see the tests: both agree on
/// every character of the recorded answers and the Latin blocks; they differ only on characters assigned after 15.1).
pub fn category(c: char) -> &'static str {
    match get_general_category(c) {
        G::UppercaseLetter => "Lu",
        G::LowercaseLetter => "Ll",
        G::TitlecaseLetter => "Lt",
        G::ModifierLetter => "Lm",
        G::OtherLetter => "Lo",
        G::NonspacingMark => "Mn",
        G::SpacingMark => "Mc",
        G::EnclosingMark => "Me",
        G::DecimalNumber => "Nd",
        G::LetterNumber => "Nl",
        G::OtherNumber => "No",
        G::ConnectorPunctuation => "Pc",
        G::DashPunctuation => "Pd",
        G::OpenPunctuation => "Ps",
        G::ClosePunctuation => "Pe",
        G::InitialPunctuation => "Pi",
        G::FinalPunctuation => "Pf",
        G::OtherPunctuation => "Po",
        G::MathSymbol => "Sm",
        G::CurrencySymbol => "Sc",
        G::ModifierSymbol => "Sk",
        G::OtherSymbol => "So",
        G::SpaceSeparator => "Zs",
        G::LineSeparator => "Zl",
        G::ParagraphSeparator => "Zp",
        G::Control => "Cc",
        G::Format => "Cf",
        G::Surrogate => "Cs",
        G::PrivateUse => "Co",
        G::Unassigned => "Cn",
        _ => "Cn",
    }
}

/// `unicodedata.name(c, None)`.
pub fn name(c: char) -> Option<String> {
    unicode_names2::name(c).map(|n| n.to_string())
}

/// `islatin` of the line pass: a letter whose Unicode name says LATIN.
pub fn is_latin(c: char) -> bool {
    category(c).starts_with('L') && name(c).is_some_and(|n| n.contains("LATIN"))
}
