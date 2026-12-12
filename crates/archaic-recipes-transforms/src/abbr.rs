//! Port of the BNE `abbr` pass (`abbr_pass.py`, prompt layout and schema `r5`): every line that holds a token of abbreviation shape is sent to
//! Qwen with its crop, its neighbour lines and the r5 rules; the candidates it lists are filtered, merged with the formula table and the
//! standard-abbreviation prior, gender-adjusted, and written under the abbreviation's `String` as `<ALTERNATIVE PURPOSE="qwen-expansion WC=x.xx">`.
//! One batch of chat requests per page; the answers are consumed in line order.
//! shortcut: the research layouts (block, sysfirst, sysrepeat, dialog, ...), `ABBR_SCHEMA=notext`, `ABBR_LANGS`, the GPU yield knobs and the
//! `abbr_expansions.jsonl` sidecar are not ported; `from_json` rejects what would select them.
use crate::TransformError;
use crate::alto_merge::{El, parse, round_even, ser};
use crate::chat::{ChatClient, ChatRequest, Content, Msg, Part, Role};
use crate::read_lines::{
    crop_polygon, crop_tall, is_space, np_median, py_isalnum, split_ws, strip,
};
use crate::tokenizer::Pieces;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::LazyLock;
use unicode_normalization::{UnicodeNormalization, char::canonical_combining_class};

const TALL: f64 = 2.0;
const PROMPT_VERSION: &str = "abbr-alts-r5";

/// The least WC an expansion needs to be written.
#[nutype::nutype(
    validate(finite, greater_or_equal = 0.0, less_or_equal = 1.0),
    default = 0.5,
    derive(Debug, Clone, Copy, PartialEq, Default, TryFrom)
)]
pub struct MinWc(f64);

#[derive(Debug, Clone, Default)]
pub struct AbbrParams {
    pub min_wc: MinWc,
    /// The model's `tokenizer.json`; the transform falls back to `QWEN_TOKENIZER`.
    pub tokenizer: Option<PathBuf>,
}

impl AbbrParams {
    /// `min_wc` (`ABBR_MIN_WC`), `tokenizer`; `prompt_layout` and `schema` only at `r5`. Anything else (`langs`, `inflight`, ...) is an error.
    pub fn from_json(j: &Value) -> Result<Self, String> {
        let mut p = Self::default();
        let Some(m) = j.as_object() else {
            return if j.is_null() {
                Ok(p)
            } else {
                Err("abbr params must be an object".into())
            };
        };
        for (k, v) in m {
            match k.as_str() {
                "min_wc" => {
                    let n = v.as_f64().ok_or("abbr param `min_wc` must be a number")?;
                    p.min_wc = MinWc::try_new(n).map_err(|e| format!("min_wc: {e}"))?;
                }
                "tokenizer" => {
                    p.tokenizer = Some(v.as_str().ok_or("`tokenizer` must be a path")?.into())
                }
                "prompt_layout" | "schema" if v == "r5" => {}
                "prompt_layout" | "schema" => {
                    return Err(format!("abbr supports only {k}=r5"));
                }
                _ => return Err(format!("unknown abbr param `{k}` (not ported)")),
            }
        }
        Ok(p)
    }
}

// ---- constants (the data tables are generated from the Python source, see the end of the file)

const W: &str = r"[ \n]{0,6}";
const S: &str = r#""([^"\\\n]|\\["\\/bfnrt])*""#;
const C: &str = r"(0(\.[0-9]{1,3})?|1(\.0{1,3})?)";

/// The guided-decoding pattern of the r5 answer, built as the Python concatenates it.
pub static ALT_RE: LazyLock<String> = LazyLock::new(|| {
    let cand = [
        r"\{",
        W,
        r#""expansion""#,
        W,
        ":",
        W,
        S,
        W,
        ",",
        W,
        r#""conf""#,
        W,
        ":",
        W,
        C,
        W,
        r"\}",
    ]
    .concat();
    let e3 = [
        r"\{",
        W,
        r#""word_idx""#,
        W,
        ":",
        W,
        "[0-9]{1,3}",
        W,
        ",",
        W,
        r#""abbr""#,
        W,
        ":",
        W,
        S,
        W,
        ",",
        W,
        r#""candidates""#,
        W,
        ":",
        W,
        r"\[",
        W,
        &cand,
        "(",
        W,
        ",",
        W,
        &cand,
        "){0,2}",
        W,
        r"\]",
        W,
        r"\}",
    ]
    .concat();
    [
        r"\{",
        W,
        r#""text""#,
        W,
        ":",
        W,
        S,
        W,
        ",",
        W,
        r#""expansions""#,
        W,
        ":",
        W,
        r"\[",
        W,
        "(",
        &e3,
        "(",
        W,
        ",",
        W,
        &e3,
        "){0,19})?",
        W,
        r"\]",
        W,
        r"\}",
    ]
    .concat()
});

static FEMCUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(la dicha|viuda|hija de|esposa|señora|sra\.|doña|religiosa|monja)\b")
        .unwrap()
});
static SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-zÁÉÍÓÚÑÜáéíóúñü]{1,4}\.$|^[A-Za-zÁÉÍÓÚÑÜáéíóúñü]+[ªº]\.?$|^[A-Za-z]\.[ªº]$")
        .unwrap()
});
static INITIAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-ZÁÉÍÓÚÑ]\.$").unwrap());
static ROMAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[IVXLC]+\.$").unwrap());
static LADY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(d\.|dª|d\.ª|da\.|d\.a|dn\.|dna\.)$").unwrap());
static EXPANSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""expansion"\s*:\s*"((?:[^"\\]|\\.)*)""#).unwrap());
static CAPS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z]\.$").unwrap());
static CAPS_NB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z]\.[,;:]?$").unwrap());

/// NFKD without combining marks, lower case (no white-space handling, unlike the read_lines fold).
fn fold(s: &str) -> String {
    s.nfkd()
        .filter(|&c| canonical_combining_class(c) == 0)
        .collect::<String>()
        .to_lowercase()
}

fn fold_set(words: &str) -> HashSet<String> {
    words.split(' ').map(fold).collect()
}

static FEM: LazyLock<HashSet<String>> = LazyLock::new(|| fold_set(FEM_WORDS));
static MAS: LazyLock<HashSet<String>> = LazyLock::new(|| fold_set(MAS_WORDS));
static AMBIG: LazyLock<HashSet<String>> = LazyLock::new(|| fold_set(AMBIG_WORDS));
static STD_MAP: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| STD.iter().copied().collect());
/// Round 5: case-insensitive, multi-letter keys only; a later key overwrites an earlier one that lower-cases the same.
static STD_CI: LazyLock<HashMap<String, &str>> = LazyLock::new(|| {
    STD.iter()
        .filter(|(k, _)| k.trim_end_matches('.').chars().count() > 1)
        .map(|(k, v)| (k.to_lowercase(), *v))
        .collect()
});

fn first_upper(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_uppercase)
}

fn std_lookup(ab: &str) -> Option<String> {
    if let Some(v) = STD_MAP.get(ab) {
        return Some((*v).into());
    }
    let v = STD_CI.get(&ab.to_lowercase())?;
    if !first_upper(ab) {
        return Some((*v).into());
    }
    let mut c = v.chars();
    Some(
        c.next()
            .into_iter()
            .flat_map(char::to_uppercase)
            .chain(c)
            .collect(),
    )
}

type Cands = Vec<(String, f64)>;

/// The Don / Doña check of `D.` and its spellings: promote the agreeing form, demote the other, keep both when the gender is open.
fn gender_adjust(ab: &str, nxt: &str, ctx: &str, cands: &mut Cands) -> &'static str {
    if !LADY.is_match(&fold(ab)) {
        return "";
    }
    let hyph = nxt.ends_with(['-', '¬']);
    let nf = fold(
        &nxt.chars()
            .filter(|&c| c == '_' || py_isalnum(c))
            .collect::<String>(),
    );
    let up = |cands: &Cands, w: &str| {
        if cands.first().is_none_or(|c| first_upper(&c.0)) {
            w.to_string()
        } else {
            w.to_lowercase()
        }
    };
    let get = |cands: &Cands, w: &str| cands.iter().position(|c| fold(&c.0) == fold(w));
    let fem = !hyph
        && (FEM.contains(&nf)
            || (FEMCUE.is_match(ctx)
                && !MAS.contains(&nf)
                && !AMBIG.contains(&nf)
                && !nf.is_empty()));
    let mas = !hyph && MAS.contains(&nf);
    if fem || mas {
        let (good, bad) = if fem {
            ("Doña", "Don")
        } else {
            ("Don", "Doña")
        };
        let (g, b) = (get(cands, good), get(cands, bad));
        let top = cands.iter().map(|c| c.1).reduce(f64::max).unwrap_or(0.9);
        match g {
            None => cands.push((up(cands, good), top.max(0.9))),
            Some(g) => cands[g].1 = cands[g].1.max(top),
        }
        if let Some(b) = b {
            if (fem && FEM.contains(&nf)) || (mas && MAS.contains(&nf)) {
                cands.remove(b);
            } else {
                cands[b].1 *= 0.3;
            }
        }
        return if fem { "fem" } else { "mas" };
    }
    let (a, o) = (get(cands, "Doña"), get(cands, "Don"));
    // round 4: the model is sure and nothing says female
    if let Some(o) = o
        && !hyph
        && cands[o].1 >= 0.99
        && !FEM.contains(&nf)
        && !FEMCUE.is_match(ctx)
    {
        if let Some(a) = a {
            cands[a].1 *= 0.3;
        }
        return "model_don";
    }
    match (a, o) {
        (None, Some(o)) => cands.push((up(cands, "Doña"), 0.8 * cands[o].1)),
        (Some(a), None) => cands.push((up(cands, "Don"), 0.8 * cands[a].1)),
        (None, None) => {
            let (d, n) = (up(cands, "Don"), up(cands, "Doña"));
            cands.extend([(d, 0.5), (n, 0.5)]);
        }
        _ => {}
    }
    "ambiguous"
}

// ---- lines

struct Line {
    /// Child indices from the root to each `String` of the line.
    strs: Vec<Vec<usize>>,
    id: String,
    poly: Option<Vec<(f64, f64)>>,
    words: Vec<String>,
    bx: [i64; 4],
    text: String,
    prev: String,
    next: String,
}

fn local(n: &str) -> &str {
    n.rsplit(':').next().unwrap_or(n)
}

fn first_polygon(e: &El) -> Option<&El> {
    (local(&e.name) == "Polygon")
        .then_some(e)
        .or_else(|| e.kids.iter().find_map(first_polygon))
}

fn num(e: &El, k: &str) -> Result<i64, TransformError> {
    match e.get(k).filter(|v| !v.is_empty()) {
        None => Ok(0),
        Some(v) => v
            .trim()
            .parse::<f64>()
            .map(|f| f as i64)
            .map_err(|_| TransformError::Input(format!("{} has a bad number in {k}", e.name))),
    }
}

/// `page_lines`: the lines of every TextBlock that is not a stamp, in document order.
fn page_lines(e: &El, path: &mut Vec<usize>, out: &mut Vec<Line>) -> Result<(), TransformError> {
    if local(&e.name) == "TextBlock" && !e.get("TYPE").unwrap_or("").eq_ignore_ascii_case("stamp") {
        for (i, tl) in e
            .kids
            .iter()
            .enumerate()
            .filter(|(_, k)| local(&k.name) == "TextLine")
        {
            let poly = match first_polygon(tl) {
                None => None,
                Some(p) => Some(
                    p.get("POINTS")
                        .unwrap_or("")
                        .split_whitespace()
                        .map(
                            |q| match q.split_once(',').map(|(x, y)| (x.parse(), y.parse())) {
                                Some((Ok(x), Ok(y))) => Ok((x, y)),
                                _ => Err(TransformError::Input(format!("bad polygon point `{q}`"))),
                            },
                        )
                        .collect::<Result<Vec<_>, _>>()?,
                ),
            };
            let (mut strs, mut words) = (vec![], vec![]);
            for (j, s) in tl
                .kids
                .iter()
                .enumerate()
                .filter(|(_, k)| local(&k.name) == "String")
            {
                let mut p = path.clone();
                p.extend([i, j]);
                strs.push(p);
                words.push(s.get("CONTENT").unwrap_or("").to_string());
            }
            out.push(Line {
                strs,
                id: tl.get("ID").unwrap_or("").into(),
                poly,
                text: words.join(" "),
                words,
                bx: [
                    num(tl, "HPOS")?,
                    num(tl, "VPOS")?,
                    num(tl, "WIDTH")?,
                    num(tl, "HEIGHT")?,
                ],
                prev: String::new(),
                next: String::new(),
            });
        }
    }
    for (i, k) in e.kids.iter().enumerate() {
        path.push(i);
        page_lines(k, path, out)?;
        path.pop();
    }
    Ok(())
}

// ---- formulas

/// The expansions the formula table gives to the words of a line, by word index (the first formula to claim a word keeps it).
fn formulas(l: &Line, form: &mut HashMap<(String, usize), &'static str>) {
    let w = &l.words;
    for i0 in 0..w.len() {
        for (seq, exp) in FORMULAS {
            let caps = seq.iter().all(|x| CAPS.is_match(x));
            let nb = [
                i0.checked_sub(1).map_or("", |i| w[i].as_str()),
                w.get(i0 + seq.len()).map_or("", String::as_str),
            ];
            if caps && nb.iter().any(|x| CAPS_NB.is_match(x)) {
                continue;
            }
            let got: Vec<&str> = w[i0..(i0 + seq.len()).min(w.len())]
                .iter()
                .map(|x| x.trim_end_matches([',', ';', ':', ')']))
                .collect();
            if got == *seq {
                for (k, e) in exp.iter().enumerate() {
                    form.entry((l.id.clone(), i0 + k)).or_insert(e);
                }
                break;
            }
        }
    }
}

// ---- the model's answer

/// Python `round(v, 4)`: the float nearest the correctly rounded decimal.
fn round4(v: f64) -> f64 {
    format!("{v:.4}").parse().unwrap_or(v)
}

#[derive(Default)]
struct Stats {
    json_unparsed: u64,
    abbr_proposed: u64,
    rejected: BTreeMap<&'static str, u64>,
    gender: BTreeMap<&'static str, u64>,
}

type Decision = (usize, String, Cands, &'static str);

/// `decide`: one line's answer to (word index, abbreviation, [[expansion, wc]], gender tag).
fn decide(
    l: &Line,
    text: &str,
    pc: &[String],
    lps: &[Option<f64>],
    form: &HashMap<(String, usize), &'static str>,
    st: &mut Stats,
) -> Vec<Decision> {
    let Ok(d) = serde_json::from_str::<Value>(text) else {
        st.json_unparsed += 1;
        return vec![];
    };
    // token spans in characters of the answer, then the `"expansion"` values located in it
    let (mut spans, mut pos) = (vec![], 0);
    for (p, lp) in pc.iter().zip(lps) {
        spans.push((pos, pos + p.chars().count(), lp.unwrap_or(0.0)));
        pos += p.chars().count();
    }
    let at = |b: usize| text[..b].chars().count();
    let vals: Vec<_> = EXPANSION
        .captures_iter(text)
        .filter_map(|c| c.get(1))
        .collect();
    let mut vi = 0;
    let (words, mut out) = (&l.words, vec![]);
    for e in d["expansions"].as_array().into_iter().flatten() {
        st.abbr_proposed += 1;
        let mut cl: Cands = vec![];
        for cnd in e["candidates"].as_array().into_iter().flatten() {
            let m = vals.get(vi);
            vi += 1;
            let lps: Vec<f64> = spans
                .iter()
                .filter(|(s0, s1, _)| m.is_some_and(|m| *s0 < at(m.end()) && *s1 > at(m.start())))
                .map(|s| s.2.exp())
                .collect();
            cl.push((
                strip(cnd["expansion"].as_str().unwrap_or("")).to_string(),
                lps.into_iter().reduce(f64::min).unwrap_or(0.0),
            ));
        }
        let wi = e["word_idx"].as_i64().unwrap_or(0) - 1;
        let ab = e["abbr"].as_str().unwrap_or("");
        let wi = usize::try_from(wi).ok().filter(|&i| i < words.len());
        let why = match wi {
            Some(wi) if words[wi] == ab => {
                if !SHAPE.is_match(ab) {
                    "shape"
                } else if INITIAL.is_match(ab)
                    && ab != "D."
                    && ab != "S."
                    && words.get(wi + 1).is_some_and(|w| first_upper(w))
                {
                    "initial"
                } else if wi == 0
                    && ab.chars().next().is_some_and(char::is_lowercase)
                    && l.prev.trim_end_matches(is_space).ends_with(['-', '¬'])
                {
                    "fragment"
                } else if ROMAN.is_match(ab) {
                    "roman"
                } else if wi == words.len() - 1
                    && l.next.chars().next().is_some_and(char::is_lowercase)
                {
                    "line_end_fragment"
                } else {
                    ""
                }
            }
            _ => "abbr_mismatch",
        };
        let Some(wi) = wi.filter(|_| why.is_empty()) else {
            *st.rejected.entry(why).or_default() += 1;
            continue;
        };
        let fab = fold(ab);
        let mut cands: Cands = cl
            .into_iter()
            .filter(|(x, _)| {
                let f = fold(x);
                !x.is_empty() && f != fab && f.trim_matches('.') != fab.trim_end_matches('.')
            })
            .collect();
        let fx = form.get(&(l.id.clone(), wi)).copied();
        if let Some(fx) = fx {
            let top = cands.iter().map(|c| c.1).reduce(f64::max).unwrap_or(0.95);
            if let Some(i) = cands.iter().position(|c| fold(&c.0) == fold(fx)) {
                cands.remove(i);
            }
            cands.insert(0, (fx.into(), top.max(0.95)));
        } else if let Some(px) = std_lookup(ab) {
            match cands.iter_mut().find(|c| fold(&c.0) == fold(&px)) {
                Some(c) => c.1 = c.1.max(0.7),
                None => cands.push((px, 0.7)),
            }
        }
        let nxt = words
            .get(wi + 1)
            .cloned()
            .unwrap_or_else(|| split_ws(&l.next).into_iter().next().unwrap_or_default());
        let g = if fx.is_some() {
            ""
        } else {
            gender_adjust(ab, &nxt, &l.text, &mut cands)
        };
        cands.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut seen = HashSet::new();
        let cc: Cands = cands
            .into_iter()
            .filter(|c| seen.insert(fold(&c.0)))
            .map(|(x, wc)| (x, round4(wc)))
            .collect();
        if !g.is_empty() {
            *st.gender.entry(g).or_default() += 1;
        }
        if !cc.is_empty() {
            out.push((wi, ab.to_string(), cc, g));
        }
    }
    out
}

pub struct AbbrOut {
    pub alto: String,
    pub stats: Value,
}

/// Expands the abbreviations of one page's ALTO. The ALTO is returned as given when nothing is written.
pub fn abbr(
    alto: &str,
    image: crate::PageImage,
    chat: &dyn ChatClient,
    pieces: &dyn Pieces,
    p: &AbbrParams,
) -> Result<AbbrOut, TransformError> {
    let mut root = parse(alto)?;
    let mut lines = vec![];
    page_lines(&root, &mut vec![], &mut lines)?;
    for n in 0..lines.len() {
        lines[n].prev = n
            .checked_sub(1)
            .map_or(String::new(), |k| lines[k].words.join(" "));
        lines[n].next = lines
            .get(n + 1)
            .map_or(String::new(), |l| l.words.join(" "));
    }
    let med = np_median(
        lines
            .iter()
            .filter(|l| l.bx[3] > 0)
            .map(|l| l.bx[3] as f64)
            .collect(),
    );
    let mut form = HashMap::new();
    let (mut jobs, mut reqs, mut im) = (vec![], vec![], None);
    for (n, l) in lines.iter().enumerate() {
        if !l.words.iter().any(|w| SHAPE.is_match(w)) {
            continue;
        }
        let im = match &mut im {
            Some(i) => i,
            None => im.insert(image()?.to_rgb8()),
        };
        let Some(poly) = l.poly.as_ref().filter(|p| p.len() >= 3) else {
            continue;
        };
        let c = if med != 0.0 && l.bx[3] as f64 > TALL * med {
            crop_tall(im, l.bx, 1.0)?
        } else {
            crop_polygon(im, poly)?
        };
        formulas(l, &mut form);
        let numbered: Vec<_> = l
            .words
            .iter()
            .enumerate()
            .map(|(i, w)| format!("{}:{w}", i + 1))
            .collect();
        let prompt = format!(
            "Previous line: {}\nNext line: {}\nThis printed line reads: {}\nWords: {}\n\n{INSTR3}",
            l.prev,
            l.next,
            l.text,
            numbered.join(" ")
        );
        jobs.push(n);
        reqs.push(ChatRequest {
            messages: vec![Msg {
                role: Role::User,
                content: Content::Parts(vec![Part::Text(prompt), Part::Image(c)]),
            }],
            max_tokens: 600,
            regex: Some(ALT_RE.clone()),
        });
    }
    let (mut st, mut plan) = (Stats::default(), vec![]);
    if !reqs.is_empty() {
        for (n, reply) in jobs.iter().zip(chat.chat_many(&reqs)) {
            let r = reply
                .map_err(|e| TransformError::Input(format!("vLLM service request failed: {e}")))?;
            let pc = pieces.pieces(&r.token_ids).map_err(TransformError::Input)?;
            for (wi, ab, cc, g) in decide(&lines[*n], &r.text, &pc, &r.logprobs, &form, &mut st) {
                plan.push((*n, wi, ab, cc, g));
            }
        }
    }
    // formula words the model did not list
    let have: HashSet<_> = plan.iter().map(|(n, wi, ..)| (*n, *wi)).collect();
    let mut formula_only = 0;
    for (n, l) in lines.iter().enumerate() {
        for (wi, w) in l.words.iter().enumerate() {
            if let Some(f) = form
                .get(&(l.id.clone(), wi))
                .filter(|_| !have.contains(&(n, wi)))
            {
                plan.push((n, wi, w.clone(), vec![((*f).into(), 0.95)], "formula_only"));
                formula_only += 1;
            }
        }
    }
    let (mut n_add, mut words_done, mut expansions, mut mismatch) = (0, 0, 0, 0);
    for (n, wi, ab, cc, _) in &plan {
        let kept: Vec<_> = cc.iter().filter(|c| c.1 >= p.min_wc.into_inner()).collect();
        if kept.is_empty() {
            continue;
        }
        let path = &lines[*n].strs[*wi];
        let s = path.iter().fold(&mut root, |e, &i| &mut e.kids[i]);
        if s.get("CONTENT") != Some(ab.as_str()) {
            mismatch += 1; // never write on a mismatch
            continue;
        }
        let prefix = s.name.rsplit_once(':').map_or("", |(p, _)| p);
        let at = s
            .kids
            .iter()
            .position(|c| local(&c.name) == "Glyph")
            .unwrap_or(s.kids.len());
        for (k, (x, wc)) in kept.iter().enumerate() {
            let mut alt = El::new(&if prefix.is_empty() {
                "ALTERNATIVE".into()
            } else {
                format!("{prefix}:ALTERNATIVE")
            });
            alt.set("PURPOSE", format!("qwen-expansion WC={wc:.2}"));
            alt.text = x.clone();
            s.kids.insert(at + k, alt);
            n_add += 1;
        }
        words_done += 1;
        expansions += kept.len();
    }
    let alto = if n_add > 0 {
        let mut out = String::from("<?xml version='1.0' encoding='UTF-8'?>\n");
        ser(&root, &mut out);
        out
    } else {
        alto.to_string()
    };
    let sorted = |m: &BTreeMap<&str, u64>| json!(m);
    let mut stats = Map::new();
    for (k, v) in [
        ("ok", json!(true)),
        ("prompt_version", json!(PROMPT_VERSION)),
        ("min_wc", json!(p.min_wc.into_inner())),
        ("pages", json!(1)),
        ("abbr_lines_called", json!(jobs.len())),
        ("abbr_words", json!(words_done)),
        ("expansions", json!(expansions)),
        ("abbr_failures", json!(0)),
        ("json_unparsed", json!(st.json_unparsed)),
        ("abbr_proposed", json!(st.abbr_proposed)),
        ("formula_only_words", json!(formula_only)),
        ("rejected", sorted(&st.rejected)),
        ("gender", sorted(&st.gender)),
        ("error", Value::Null),
        (
            "expansions_per_page",
            json!(round_even(expansions as f64 * 100.0) / 100.0),
        ),
    ] {
        stats.insert(k.into(), v);
    }
    if mismatch > 0 {
        stats.insert("write_mismatch".into(), json!(mismatch));
    }
    Ok(AbbrOut {
        alto,
        stats: Value::Object(stats),
    })
}

// ---- data tables, generated from services/passes/bne/abbr_pass.py (INSTR3, FEM, MAS, AMBIG, FORMULAS, STD)
const INSTR3: &str = "List the abbreviated words in this line. For each, give up to 3 candidate expansions, most likely first, each with a confidence between 0 and 1. Do not change the text. Do not expand personal initials (a single capital letter + '.' before a surname). Do not list words that are not abbreviations (an accent change is not an expansion). When you expand an abbreviation, first determine the grammatical gender of the word or name that follows it (or that it refers to), and make the expansion agree with it. For example: D. + female name → Doña, D. + male name → Don; Sr./Sra., Excmo./Excma., Ilmo./Ilma., dho./dha. (dicho/dicha) follow the noun's gender. If the gender cannot be determined from the line and its neighbours, give the expansion a lower confidence.\nExamples (input line -> output):\n\"D. Valentina Pérez, viuda de\" -> {\"text\":\"D. Valentina Pérez, viuda de\",\"expansions\":[{\"word_idx\":1,\"abbr\":\"D.\",\"candidates\":[{\"expansion\":\"Doña\",\"conf\":0.95}]}]}\n\"por D. Juan Valera\" -> {\"text\":\"por D. Juan Valera\",\"expansions\":[{\"word_idx\":2,\"abbr\":\"D.\",\"candidates\":[{\"expansion\":\"Don\",\"conf\":0.97}]}]}\n\"D. Trinidad Gómez\" -> {\"text\":\"D. Trinidad Gómez\",\"expansions\":[{\"word_idx\":1,\"abbr\":\"D.\",\"candidates\":[{\"expansion\":\"Doña\",\"conf\":0.6},{\"expansion\":\"Don\",\"conf\":0.5}]}]}   (gender unclear: both)\n\"Dª Rosa y la Sra. Marquesa\" -> {\"text\":\"Dª Rosa y la Sra. Marquesa\",\"expansions\":[{\"word_idx\":1,\"abbr\":\"Dª\",\"candidates\":[{\"expansion\":\"Doña\",\"conf\":0.95}]},{\"word_idx\":5,\"abbr\":\"Sra.\",\"candidates\":[{\"expansion\":\"Señora\",\"conf\":0.95}]}]}\n\"Loc. cit.\" -> {\"text\":\"Loc. cit.\",\"expansions\":[{\"word_idx\":1,\"abbr\":\"Loc.\",\"candidates\":[{\"expansion\":\"loco\",\"conf\":0.8},{\"expansion\":\"lugar\",\"conf\":0.4}]},{\"word_idx\":2,\"abbr\":\"cit.\",\"candidates\":[{\"expansion\":\"citato\",\"conf\":0.8},{\"expansion\":\"citado\",\"conf\":0.6}]}]}\n\"por J. Rius y M. Garnier\" -> {\"text\":\"por J. Rius y M. Garnier\",\"expansions\":[]}   (personal initials are NOT expanded)\n\"dijo q. á la dha. casa\" -> {\"text\":\"dijo q. á la dha. casa\",\"expansions\":[{\"word_idx\":2,\"abbr\":\"q.\",\"candidates\":[{\"expansion\":\"que\",\"conf\":0.9}]},{\"word_idx\":5,\"abbr\":\"dha.\",\"candidates\":[{\"expansion\":\"dicha\",\"conf\":0.9}]}]}\nAnswer only with JSON of the form {\"text\":\"...\",\"expansions\":[{\"word_idx\":1,\"abbr\":\"...\",\"candidates\":[{\"expansion\":\"...\",\"conf\":0.9}]}]}.";
const FEM_WORDS: &str = "María Josefa Juana Francisca Antonia Dolores Carmen Isabel Manuela Teresa Ana Rosa Concepción Concha Mercedes Pilar Ramona Joaquina Vicenta Luisa Catalina Margarita Petra Josefina Amalia Elena Elisa Emilia Eugenia Julia Clara Inés Lucía Magdalena Paula Rafaela Valentina Victoria Agustina Asunción Encarnación Engracia Felisa Fermina Gertrudis Gregoria Isidora Leonor Matilde Micaela Natividad Nicolasa Paz Remedios Sofía Tomasa Ventura Beatriz Casilda Celestina Clotilde Eulalia Faustina Filomena Gabriela Genoveva Juliana Lorenza Marcelina Mariana Patrocinio Purificación Rita Rosalía Salvadora Soledad Susana Victoriana Virginia Adelaida Adela Aurora Blanca Carlota Cecilia Emilia Esperanza Eusebia Fernanda Gloria Leocadia Luciana Mónica Pascuala Polonia Prudencia Raimunda Sabina Segunda Severa Sinforosa Valeriana Viuda";
const MAS_WORDS: &str = "Juan José Francisco Antonio Manuel Pedro Luis Joaquín Ramón Miguel Vicente Rafael Fernando Carlos Andrés Pablo Tomás Felipe Agustín Ricardo Federico Eduardo Enrique Emilio Fermín Gabriel Gregorio Ignacio Jaime Jorge Julián Lorenzo Mariano Martín Mateo Nicolás Ramiro Román Salvador Santiago Sebastián Severo Valentín Víctor Alfonso Alberto Alejandro Augusto Benito Bernardo Claudio Diego Domingo Esteban Eugenio Félix Gonzalo Guillermo Gumersindo Isidro Juliano León Marcelino Mauricio Narciso Pascual Patricio Pío Prudencio Raimundo Segundo Silvestre Teodoro Valeriano Joaquim Juli Josep Rafel Gaspar Baltasar Melchor Cayetano Celestino Cristóbal Dámaso Eusebio Faustino Florencio Ildefonso Macario Modesto Laureano Oscar Óscar Teodolindo Rafał Adolfo Agapito Alejo Amadeo Anselmo Arturo Basilio Benigno Bruno Camilo Casimiro Ceferino Ciriaco Clemente Conrado Cosme Crisanto Daniel Demetrio Desiderio Dionisio Edmundo Eladio Eloy Emiliano Ernesto Evaristo Ezequiel Fabián Facundo Fidel Francesc Genaro Gerardo Germán Gil Hermenegildo Higinio Hilario Honorio Horacio Isaac Jacinto Jenaro Jerónimo Juli Justo Leandro Leopoldo Lucas Luciano Máximo Marcos Marcial Matías Moisés Nemesio Nicanor Norberto Octavio Olegario Pelayo Plácido Policarpo Primitivo Rogelio Rufino Saturnino Serafín Simón Sixto Teófilo Telesforo Timoteo Toribio Urbano Valentín Venancio Wenceslao Zacarías Albert Jean Pierre Henri Charles Louis Paul Georges Emile Jules Albert Karl Wilhelm Friedrich Heinrich Otto Giuseppe Giovanni Carlo Luigi Pietro Paolo";
const AMBIG_WORDS: &str =
    "Trinidad Rosario Cruz Reyes Guadalupe Jesús Sacramento Consolación Belén Angeles Ángeles";
const FORMULAS: &[(&[&str], &[&str])] = &[
    (&["Q.", "E.", "P.", "D."], &["que", "en", "paz", "descanse"]),
    (&["q.", "b.", "s.", "m."], &["que", "besa", "su", "mano"]),
    (&["q.", "b.", "s.", "p."], &["que", "besa", "sus", "pies"]),
    (&["Q.", "B.", "S.", "M."], &["que", "besa", "su", "mano"]),
    (&["S.", "S.", "S."], &["su", "seguro", "servidor"]),
    (&["Q.", "D.", "G."], &["que", "Dios", "guarde"]),
    (&["q.", "D.", "g."], &["que", "Dios", "guarde"]),
    (&["D.", "E.", "P."], &["descanse", "en", "paz"]),
    (&["R.", "I.", "P."], &["requiescat", "in", "pace"]),
    (&["S.", "M."], &["Su", "Majestad"]),
    (&["V.", "M."], &["Vuestra", "Majestad"]),
    (&["V.", "E."], &["Vuestra", "Excelencia"]),
    (&["V.", "S."], &["Vuestra", "Señoría"]),
    (&["S.", "A."], &["Su", "Alteza"]),
    (&["N.", "S."], &["Nuestro", "Señor"]),
    (&["P.", "D."], &["post", "data"]),
    (&["Vds."], &["Ustedes"]),
    (&["Uds."], &["Ustedes"]),
    (&["Vd."], &["Usted"]),
    (&["Ud."], &["Usted"]),
    (&["Rdmo."], &["Reverendísimo"]),
    (&["Rdma."], &["Reverendísima"]),
    (&["s.", "f."], &["sustantivo", "femenino"]),
    (&["s.", "m."], &["sustantivo", "masculino"]),
    (&["Loc.", "cit."], &["loco", "citato"]),
    (&["loc.", "cit."], &["loco", "citato"]),
    (&["op.", "cit."], &["opere", "citato"]),
    (&["ob.", "cit."], &["obra", "citada"]),
];
const STD: &[(&str, &str)] = &[
    ("gr.", "griego"),
    ("lat.", "latín"),
    ("fr.", "francés"),
    ("ingl.", "inglés"),
    ("al.", "alemán"),
    ("it.", "italiano"),
    ("pl.", "plural"),
    ("sing.", "singular"),
    ("adj.", "adjetivo"),
    ("adv.", "adverbio"),
    ("cap.", "capítulo"),
    ("pág.", "página"),
    ("págs.", "páginas"),
    ("núm.", "número"),
    ("vol.", "volumen"),
    ("t.", "tomo"),
    ("ed.", "edición"),
    ("etc.", "etcétera"),
    ("id.", "ídem"),
    ("íd.", "ídem"),
    ("ib.", "ibídem"),
    ("ibíd.", "ibídem"),
    ("Dr.", "Doctor"),
    ("Dres.", "Doctores"),
    ("Sr.", "Señor"),
    ("Sra.", "Señora"),
    ("Sres.", "Señores"),
    ("Srta.", "Señorita"),
    ("Excmo.", "Excelentísimo"),
    ("Excma.", "Excelentísima"),
    ("Ilmo.", "Ilustrísimo"),
    ("Ilma.", "Ilustrísima"),
    ("ptas.", "pesetas"),
    ("pts.", "pesetas"),
    ("rs.", "reales"),
    ("Sto.", "Santo"),
    ("Sta.", "Santa"),
    ("Ntra.", "Nuestra"),
    ("Ntro.", "Nuestro"),
    ("C.ª", "Compañía"),
    ("Cía.", "Compañía"),
    ("dho.", "dicho"),
    ("dha.", "dicha"),
    ("Admón.", "Administración"),
    ("Gral.", "General"),
    ("admón.", "administración"),
    ("apdo.", "apartado"),
    ("avda.", "avenida"),
    ("c.", "calle"),
    ("Núm.", "Número"),
    ("cts.", "céntimos"),
    ("kg.", "kilogramos"),
    ("gr", "gramos"),
    ("ej.", "ejemplo"),
    ("Sin.", "Sinónimo"),
    ("sin.", "sinónimo"),
    ("Rdo.", "Reverendo"),
    ("P.", "Padre"),
    ("Fr.", "Fray"),
    ("Lic.", "Licenciado"),
    ("Ldo.", "Licenciado"),
    ("q.", "que"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> Value {
        serde_json::from_str(&archaic_recipes_testkit::read("oracle/abbr_vectors.json")).unwrap()
    }

    #[test]
    fn std_lookup_table() {
        for c in vectors()["std"].as_array().unwrap() {
            let ab = c["ab"].as_str().unwrap();
            assert_eq!(std_lookup(ab).as_deref(), c["want"].as_str(), "{ab}");
        }
    }

    #[test]
    fn gender_adjust_table() {
        let pairs = |v: &Value| -> Cands {
            v.as_array()
                .unwrap()
                .iter()
                .map(|c| (c[0].as_str().unwrap().to_string(), c[1].as_f64().unwrap()))
                .collect()
        };
        let mut tags = HashSet::new();
        for c in vectors()["gender"].as_array().unwrap() {
            let mut cands = pairs(&c["cands"]);
            let tag = gender_adjust(
                c["ab"].as_str().unwrap(),
                c["nxt"].as_str().unwrap(),
                c["ctx"].as_str().unwrap(),
                &mut cands,
            );
            assert_eq!(cands, pairs(&c["want"]), "{c}");
            assert_eq!(tag, c["tag"].as_str().unwrap(), "{c}");
            tags.insert(tag);
        }
        assert_eq!(tags.len(), 5, "{tags:?}");
    }
}
