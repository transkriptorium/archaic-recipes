//! Port of `grounding.py` and `grounding2.py` (the post-generation grounding filter of the describe pass): capitalised names and dates of a
//! description, fold-matched against the text the model was given. Flags only; the description is never changed.
//! shortcut: `\d` and `\w` follow the regex crate's Unicode classes, which may differ from Python's on exotic characters.
use crate::read_lines::{fold, split_ws};
use regex::Regex;
use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

const MESES: [(&str, u32); 13] = [
    ("enero", 31),
    ("febrero", 29),
    ("marzo", 31),
    ("abril", 30),
    ("mayo", 31),
    ("junio", 30),
    ("julio", 31),
    ("agosto", 31),
    ("septiembre", 30),
    ("setiembre", 30),
    ("octubre", 31),
    ("noviembre", 30),
    ("diciembre", 31),
];
const MES_N: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];
const STOP_WORDS: &str = "La El Los Las Un Una Unos Unas En Esta Este Estos Estas Es Se Su Sus Al Del De Y A Con Por Para Que Como Sobre Junto Ilustración Imagen Grabado \
Dibujo Muestra Representa Aparece Acompaña Retrato Escena Vista Página Texto Pie No Puede Determinar Arriba Abajo Izquierda Derecha Centro Fondo Primer Plano \
También Además Varios Varias Dos Tres Un Una Otra Otro Parece Probablemente Posiblemente Revista Periódico Anuncio Artículo Título";
const STOP2_EXTRA: &str = "acompanan muestran representan aparecen incluye incluyen destaca destacan segun durante siglo todos todas cada ambos ambas entre tras bajo ademas asimismo finalmente";
const JOIN: [&str; 13] = [
    "y", "e", "de", "del", "la", "las", "los", "el", "da", "von", "van", "en", "a",
];
/// Spanish form -> forms that may appear in the printed text (folded), in the Python table's order.
const PLACES: [(&str, &[&str]); 26] = [
    (
        "nueva york",
        &["new york", "new-york", "newyork", "n. york", "n.york"],
    ),
    ("londres", &["london"]),
    ("paris", &["paris"]),
    ("filipinas", &["philippines", "philipinas"]),
    (
        "estados unidos",
        &[
            "united states",
            "u. s.",
            "u.s.",
            "e. u.",
            "ee. uu.",
            "eeuu",
            "estados-unidos",
        ],
    ),
    ("nueva orleans", &["new orleans", "new-orleans"]),
    ("filadelfia", &["philadelphia"]),
    ("gran bretana", &["great britain", "gran-bretana"]),
    ("inglaterra", &["england"]),
    ("alemania", &["germany", "deutschland"]),
    ("munich", &["munchen", "munich"]),
    ("viena", &["wien", "vienna"]),
    ("bruselas", &["bruxelles", "brussels"]),
    ("amberes", &["antwerpen", "anvers"]),
    ("ginebra", &["geneve", "geneva"]),
    ("lisboa", &["lisbon"]),
    ("burdeos", &["bordeaux"]),
    ("marsella", &["marseille"]),
    ("florencia", &["firenze", "florence"]),
    ("napoles", &["napoli", "naples"]),
    ("venecia", &["venezia", "venice"]),
    ("roma", &["rome"]),
    ("berlin", &["berlin"]),
    ("moscu", &["moscow", "moskva"]),
    ("pekin", &["peking", "beijing"]),
    ("singapur", &["singapour", "singapore"]),
];

static STOP: LazyLock<HashSet<String>> =
    LazyLock::new(|| STOP_WORDS.split_whitespace().map(fold).collect());
static STOP2: LazyLock<HashSet<String>> = LazyLock::new(|| {
    STOP.iter()
        .cloned()
        .chain(STOP2_EXTRA.split(' ').map(String::from))
        .collect()
});
static NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b[A-ZÁÉÍÓÚÑÜ][\wáéíóúñüàèìòùç'’\.-]*(?:\s+(?:de|del|la|las|los|y|el|da|von|van)?\s*[A-ZÁÉÍÓÚÑÜ][\wáéíóúñüàèìòùç'’\.-]*)*").unwrap()
});
static DATE: LazyLock<Regex> = LazyLock::new(|| {
    let meses: Vec<_> = MESES.iter().map(|m| m.0).collect();
    Regex::new(&format!(
        r"(?i)\b(\d{{1,2}})\s+de\s+({})\b(?:\s+de\s+(\d{{3,4}}))?|\b(1[5-9]\d\d)\b",
        meses.join("|")
    ))
    .unwrap()
});
static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\-\.’']+").unwrap());
static ROMAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[IVXLCDM]+$").unwrap());
static NON_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\w]+").unwrap());
static HYPHENATED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\w+)[-¬]\s+(\w+)").unwrap());
static SENTENCE_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.\s+").unwrap());

fn trim_name(s: &str) -> &str {
    s.trim_matches(|c| " .,'’-".contains(c))
}

/// `date_es`: '1850-01-01' -> '1 de enero de 1850'; '' where the Python's int() or index raises.
pub fn date_es(iso: &str) -> String {
    let head: String = iso.chars().take(10).collect();
    let parts: Vec<&str> = head.split('-').collect();
    let int = |s: &str| s.trim().trim_start_matches('+').parse::<i64>().ok();
    let [y, m, d] = parts[..] else {
        return String::new();
    };
    let (Some(y), Some(m), Some(d)) = (int(y), int(m), int(d)) else {
        return String::new();
    };
    // a negative index counts from the end, as in Python
    let i = if m - 1 < 0 { m - 1 + 12 } else { m - 1 };
    match usize::try_from(i).ok().and_then(|i| MES_N.get(i)) {
        Some(mes) => format!("{d} de {mes} de {y}"),
        None => String::new(),
    }
}

/// The value of a non-ASCII Unicode decimal digit (category Nd): the digits come in runs of ten starting at a zero.
fn digit(c: char) -> Option<u32> {
    use unicode_general_category::{GeneralCategory::DecimalNumber, get_general_category};
    let nd = |u: u32| char::from_u32(u).is_some_and(|c| get_general_category(c) == DecimalNumber);
    let mut start = c as u32;
    nd(start).then(|| {
        while start > 0 && nd(start - 1) {
            start -= 1;
        }
        (c as u32 - start) % 10
    })
}

/// The date half shared by both versions: (ungrounded, impossible) additions for the dates of `desc`.
fn dates(desc: &str, f: &str, ung: &mut Vec<String>, imp: &mut Vec<String>) {
    for m in DATE.captures_iter(desc) {
        if let Some(day) = m.get(1) {
            // `int()` reads any Unicode decimal digit
            let ascii: String = day
                .as_str()
                .chars()
                .filter_map(|c| c.to_digit(10).or_else(|| digit(c)))
                .map(|d| char::from(b'0' + d as u8))
                .collect();
            let (Ok(d), mes) = (ascii.parse::<u32>(), m[2].to_lowercase()) else {
                continue;
            };
            let all = m[0].to_string();
            if d > MESES.iter().find(|x| x.0 == mes).map_or(31, |x| x.1) {
                imp.push(all.clone());
            }
            if !f.contains(&fold(&format!("{d} de {mes}"))) && !f.contains(&fold(&all)) {
                ung.push(all);
            }
        } else if let Some(y) = m.get(4).filter(|y| !f.contains(y.as_str())) {
            ung.push(y.as_str().to_string());
        }
    }
}

fn sorted(v: Vec<String>) -> Vec<String> {
    v.into_iter().collect::<BTreeSet<_>>().into_iter().collect()
}

/// `grounding.ground`: names must appear whole in the source, dates as in v2. Returns (ungrounded, impossible_dates).
pub fn ground(desc: &str, src: &str) -> (Vec<String>, Vec<String>) {
    let f = fold(src);
    let (mut ung, mut imp) = (vec![], vec![]);
    for m in NAME.find_iter(desc) {
        let mut cand = trim_name(m.as_str()).to_string();
        let words = split_ws(&cand);
        if words.len() == 1 && (STOP.contains(&fold(&cand)) || cand.chars().count() < 3) {
            continue;
        }
        if words.len() > 1 && STOP.contains(&fold(&words[0])) {
            cand = words[1..].join(" ");
        }
        let fc = fold(&cand);
        if !fc.is_empty() && !STOP.contains(&fc) && !f.contains(&fc) {
            ung.push(cand);
        }
    }
    dates(desc, &f, &mut ung, &mut imp);
    (sorted(ung), sorted(imp))
}

/// The source's words, plus the joined form of words hyphenated across a line end.
fn words_of(src: &str) -> HashSet<String> {
    let f = fold(src);
    let mut w: HashSet<String> = NON_WORD
        .split(&f)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    w.extend(
        HYPHENATED
            .captures_iter(&f)
            .map(|c| format!("{}{}", &c[1], &c[2])),
    );
    w
}

/// `grounding2.ground2`: word-level name matching against the full page text, with the PLACES exonym table. Returns (ungrounded, impossible_dates).
pub fn ground2(desc: &str, src: &str) -> (Vec<String>, Vec<String>) {
    let f = fold(src);
    let w = words_of(src);
    let (mut ung, mut imp) = (vec![], vec![]);
    let cands: Vec<String> = NAME
        .find_iter(desc)
        .flat_map(|m| {
            SENTENCE_END
                .split(m.as_str())
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .filter(|c| !trim_name(c).is_empty())
        .collect();
    for cand in cands {
        let mut cand = trim_name(&cand).to_string();
        let words = split_ws(&cand);
        if words.is_empty()
            || (words.len() == 1 && (STOP2.contains(&fold(&cand)) || cand.chars().count() < 3))
        {
            continue;
        }
        if words.len() > 1 && STOP.contains(&fold(&words[0])) {
            cand = words[1..].join(" ");
        }
        let mut fc = fold(&cand);
        if fc.is_empty() || STOP.contains(&fc) {
            continue;
        }
        let cw: Vec<&str> = SPLIT
            .split(&cand)
            .filter(|s| !s.is_empty() && !ROMAN.is_match(s))
            .collect();
        fc = fold(&cw.join(" "));
        for (es, alts) in PLACES {
            if fc.contains(es) && alts.iter().any(|a| f.contains(a)) {
                fc = fc.replace(es, " ");
            }
        }
        let missing = SPLIT
            .split(&fc)
            .filter(|s| !s.is_empty() && !JOIN.contains(s) && !STOP2.contains(*s))
            .any(|s| !w.contains(s));
        if missing {
            ung.push(cand);
        }
    }
    dates(desc, &f, &mut ung, &mut imp);
    (sorted(ung), sorted(imp))
}
