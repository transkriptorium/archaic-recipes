//! What a recipe says to people about itself: texts, in one language or several. They are carried and checked, and no run reads them.
use crate::check::CheckError;
use crate::recipe::Recipe;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// A text for people: a string, or one string per language code, `{en: "...", es: "..."}`. It serialises as it was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Text {
    /// The same for every language.
    Plain(String),
    /// By language code, in the order of the file.
    Languages(IndexMap<String, String>),
}

impl Default for Text {
    fn default() -> Self {
        Text::Plain(String::new())
    }
}

impl Text {
    /// The text in `lang` (compared exactly: `es-ES` is not `es`), else in English, else the first one.
    pub fn get(&self, lang: &str) -> &str {
        match self {
            Text::Plain(s) => s,
            Text::Languages(all) => {
                let found = all.get(lang).or_else(|| all.get("en"));
                found
                    .or_else(|| all.values().next())
                    .map_or("", String::as_str)
            }
        }
    }

    /// Whether it says nothing in any language.
    pub fn is_empty(&self) -> bool {
        match self {
            Text::Plain(s) => s.trim().is_empty(),
            Text::Languages(all) => all.values().all(|s| s.trim().is_empty()),
        }
    }

    fn problem(&self) -> Option<String> {
        match self {
            Text::Plain(s) => s.trim().is_empty().then(|| "it is empty".into()),
            Text::Languages(all) if all.is_empty() => Some("it has no language".into()),
            Text::Languages(all) => all.iter().find_map(|(code, s)| {
                if !is_language(code) {
                    return Some(format!(
                        "`{code}` is not a language code such as `en` or `pt-BR`"
                    ));
                }
                s.trim()
                    .is_empty()
                    .then(|| format!("it is empty in `{code}`"))
            }),
        }
    }
}

/// Two or three small letters, then any subtags: `es`, `ast`, `pt-BR`, `zh-Hant`.
fn is_language(code: &str) -> bool {
    let mut parts = code.split('-');
    let first = parts.next().unwrap_or("");
    matches!(first.len(), 2..=3)
        && first.bytes().all(|b| b.is_ascii_lowercase())
        && parts.all(|p| matches!(p.len(), 2..=8) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// A part of the recipe that belongs together for a reader: its nodes name it with `stage:`. The stages are in the order they are shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stage {
    pub id: String,
    pub title: Text,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<Text>,
}

/// What is wrong with the recipe's texts, stages and value titles, and with what its parameters say about when they count.
pub(crate) fn problems(r: &Recipe) -> Vec<CheckError> {
    let mut errs = vec![];
    let mut text = |at: String, t: Option<&Text>| {
        if let Some(why) = t.and_then(Text::problem) {
            errs.push(CheckError::BadText { at, why });
        }
    };
    text("title".into(), r.title.as_ref());
    text("doc".into(), r.doc.as_ref());
    for s in &r.stages {
        text(format!("stage `{}`, title", s.id), Some(&s.title));
        text(format!("stage `{}`, doc", s.id), s.doc.as_ref());
    }
    for p in &r.params {
        text(format!("param `{}`, title", p.name), p.title.as_ref());
        // an absent one is an empty string
        let doc = Some(&p.doc).filter(|d| **d != Text::default());
        text(format!("param `{}`, doc", p.name), doc);
        for (v, t) in &p.value_titles {
            text(format!("param `{}`, title of `{v}`", p.name), Some(t));
        }
    }
    for n in &r.nodes {
        text(format!("node `{}`, title", n.id), n.title.as_ref());
        text(format!("node `{}`, doc", n.id), n.doc.as_ref());
    }
    let mut stages = BTreeSet::new();
    for s in r.stages.iter().filter(|s| !stages.insert(&s.id)) {
        errs.push(CheckError::DuplicateStage(s.id.clone()));
    }
    for n in &r.nodes {
        if let Some(s) = n.stage.as_ref().filter(|s| !stages.contains(s)) {
            errs.push(CheckError::UnknownStage {
                node: n.id.clone(),
                stage: s.clone(),
            });
        }
    }
    for p in &r.params {
        if let Some(why) = p.when_problem(&r.params) {
            errs.push(CheckError::BadParamWhen {
                param: p.name.clone(),
                why,
            });
        }
        let known = |v: &&String| p.values.as_ref().is_some_and(|all| all.contains(v));
        for v in p.value_titles.keys().filter(|v| !known(v)) {
            errs.push(CheckError::UnknownValue {
                param: p.name.clone(),
                value: v.clone(),
            });
        }
    }
    errs
}
