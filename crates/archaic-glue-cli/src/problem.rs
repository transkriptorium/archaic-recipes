//! What is wrong with a function, for a page that marks it in the text and says it in the reader's language: found by `check`, or by the compiler.
use crate::walled::clean;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// A rule of `check` that is broken.
#[derive(Debug, Clone, PartialEq)]
pub struct Wrong {
    /// Stable: the key of the sentence.
    pub code: &'static str,
    /// What the sentence needs.
    pub values: BTreeMap<&'static str, String>,
    pub file: Option<String>,
    /// The sentence in English.
    pub message: String,
}

impl Wrong {
    pub fn new(
        code: &'static str,
        file: &str,
        values: &[(&'static str, &str)],
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            values: values.iter().map(|(k, v)| (*k, v.to_string())).collect(),
            file: (!file.is_empty()).then(|| file.into()),
            message: message.into(),
        }
    }

    pub fn unreadable(file: &str, why: impl std::fmt::Display) -> Self {
        let why = why.to_string();
        Self::new(
            "file_unreadable",
            file,
            &[("file", file), ("why", &why)],
            format!("{file}: {why}"),
        )
    }
}

impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<Wrong> for String {
    fn from(w: Wrong) -> Self {
        w.message
    }
}

/// Lines and columns from 1, a column being a character; the end is behind the last one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Change {
    pub file: String,
    pub line: u64,
    pub column: u64,
    pub to_line: u64,
    pub to_column: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Fix {
    pub message: String,
    /// They don't overlap, and are sorted by place.
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    pub severity: &'static str,
    /// `compiler`, or `gateway` for a rule of `check`.
    pub source: &'static str,
    pub code: Option<String>,
    pub values: BTreeMap<&'static str, String>,
    pub message: String,
    pub label: Option<String>,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub column: Option<u64>,
    pub to_line: Option<u64>,
    pub to_column: Option<u64>,
    pub fix: Option<Fix>,
}

impl From<&Wrong> for Problem {
    fn from(w: &Wrong) -> Self {
        Self {
            severity: "error",
            source: "gateway",
            code: Some(w.code.into()),
            values: w.values.clone(),
            message: w.message.clone(),
            label: None,
            file: w.file.clone(),
            line: None,
            column: None,
            to_line: None,
            to_column: None,
            fix: None,
        }
    }
}

/// Characters of a message or a label.
const WORDS: usize = 2000;

fn words(v: &Value) -> Option<String> {
    let text = clean(v.as_str()?.replace('\n', " ").as_bytes());
    let end = text.char_indices().nth(WORDS).map(|(i, _)| i);
    let text = end.map_or(text.as_str(), |e| &text[..e]);
    (!text.is_empty()).then(|| text.into())
}

/// Reads what the compiler says about the function in the folder `krate` of the workspace. `head`: the last line of `src/lib.rs` that no fix may touch.
pub struct Reader<'a> {
    pub krate: &'a str,
    pub head: u64,
}

impl Reader<'_> {
    /// The place of a span in the function's files. What a macro has made is where the function calls it.
    fn place(&self, span: &Value) -> Option<(String, [u64; 4])> {
        let mut s = span;
        loop {
            let file = s["file_name"].as_str()?;
            if let Some(file) = file
                .strip_prefix(self.krate)
                .and_then(|f| f.strip_prefix('/'))
            {
                let n = |k: &str| s[k].as_u64();
                let at = [
                    n("line_start")?,
                    n("column_start")?,
                    n("line_end")?,
                    n("column_end")?,
                ];
                return Some((file.into(), at));
            }
            s = s.get("expansion")?.get("span")?;
        }
    }

    fn fix(&self, message: &Value) -> Option<Fix> {
        let from = |m: &Value| {
            let spans = m["spans"].as_array()?;
            let new: Vec<_> = spans
                .iter()
                .filter(|s| s["suggested_replacement"].is_string())
                .collect();
            let sure = |s: &&Value| s["suggestion_applicability"] == "MachineApplicable";
            if new.is_empty() || !new.iter().all(sure) {
                return None;
            }
            let mut changes = vec![];
            for s in new {
                // in the text itself: what a macro has made can't be changed there
                if !s["expansion"].is_null() {
                    return None;
                }
                let (file, [line, column, to_line, to_column]) = self.place(s)?;
                if file == "src/lib.rs" && line <= self.head {
                    return None;
                }
                let text = s["suggested_replacement"].as_str()?.into();
                changes.push(Change {
                    file,
                    line,
                    column,
                    to_line,
                    to_column,
                    text,
                });
            }
            changes.sort();
            let apart = |w: &[Change]| {
                w[0].file != w[1].file || (w[0].to_line, w[0].to_column) <= (w[1].line, w[1].column)
            };
            let message = words(&m["message"]).unwrap_or_default();
            changes
                .windows(2)
                .all(apart)
                .then_some(Fix { message, changes })
        };
        message["children"].as_array()?.iter().find_map(from)
    }

    /// One message of the compiler; `None` for its last words about all the others.
    pub fn problem(&self, m: &Value) -> Option<Problem> {
        let severity = match m["level"].as_str()? {
            l if l.starts_with("error") => "error",
            "warning" => "warning",
            _ => return None,
        };
        let message = words(&m["message"])?;
        let spans = m["spans"].as_array()?;
        let total = message.starts_with("aborting due to") || message.ends_with(" emitted");
        if spans.is_empty() && m["code"].is_null() && total {
            return None;
        }
        let first = spans.iter().find(|s| s["is_primary"] == true);
        let place = first.and_then(|s| self.place(s));
        let (file, at) = place.map_or((None, None), |(f, at)| (Some(f), Some(at)));
        Some(Problem {
            severity,
            source: "compiler",
            code: words(&m["code"]["code"]),
            values: BTreeMap::new(),
            message,
            label: first.and_then(|s| words(&s["label"])),
            file,
            line: at.map(|a| a[0]),
            column: at.map(|a| a[1]),
            to_line: at.map(|a| a[2]),
            to_column: at.map(|a| a[3]),
            fix: self.fix(m),
        })
    }
}

/// The line that opens the function's body: what stands up to it is written by whoever makes the frame of the function, and not by hand.
pub fn head_of(lib: &str) -> u64 {
    let lines = || lib.lines().enumerate();
    let mark = lines().find(|(_, l)| l.contains("#[archaic_glue::function"));
    let from = mark.map_or(0, |(i, _)| i);
    let open = lines()
        .skip(from)
        .find(|(_, l)| l.trim_end().ends_with('{'));
    open.map_or(0, |(i, _)| i as u64 + 1)
}
