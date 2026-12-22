//! What a recipe says to people about itself: texts, in one language or several. They are carried and checked, and no run reads them.
use crate::check::CheckError;
use crate::params::when_problem;
use crate::recipe::{NodeKind, Recipe};
use indexmap::IndexMap;
use serde::de::{self, Deserializer, MapAccess, Unexpected, Visitor};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Most characters of a title and of a `doc`, and most languages of a text.
const TITLE: usize = 200;
const DOC: usize = 2000;
const LANGUAGES: usize = 20;

/// A text for people: a string, or one string per language code, `{en: "...", es: "..."}`. It serialises as it was written. It is plain text: whoever shows it
/// escapes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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

    /// What is wrong with it, as a text of at most `most` characters.
    fn problem(&self, most: usize) -> Option<String> {
        let bad = |s: &str| {
            let hidden = |c: &char| {
                let direction = matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
                direction || (c.is_control() && !matches!(c, '\n' | '\t'))
            };
            if s.trim().is_empty() {
                return Some("it is empty".to_string());
            }
            if let Some(c) = s.chars().find(hidden) {
                return Some(format!("it has the hidden character U+{:04X}", c as u32));
            }
            let n = s.chars().count();
            (n > most).then(|| format!("it has {n} characters, at most {most} are allowed"))
        };
        match self {
            Text::Plain(s) => bad(s),
            Text::Languages(all) if all.is_empty() => Some("it has no language".into()),
            Text::Languages(all) if all.len() > LANGUAGES => Some(format!(
                "it has {} languages, at most {LANGUAGES} languages are allowed",
                all.len()
            )),
            Text::Languages(all) => all.iter().find_map(|(code, s)| {
                if !is_language(code) {
                    return Some(format!(
                        "`{code}` is not a language code such as `en` or `pt-BR`"
                    ));
                }
                bad(s).map(|why| format!("in `{code}` {why}"))
            }),
        }
    }
}

/// Reads a text; a bare number, `true` or nothing at all is one too, as YAML writes them without quotes.
struct Reader {
    /// Whether it may be a map of languages.
    languages: bool,
}

impl<'de> de::DeserializeSeed<'de> for Reader {
    type Value = Text;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Text, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Reader {
    type Value = Text;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.languages {
            "a text, or a map from language code to text"
        } else {
            "a text"
        })
    }
    fn visit_str<E>(self, s: &str) -> Result<Text, E> {
        Ok(Text::Plain(s.into()))
    }
    fn visit_unit<E>(self) -> Result<Text, E> {
        Ok(Text::default())
    }
    fn visit_bool<E>(self, v: bool) -> Result<Text, E> {
        Ok(Text::Plain(v.to_string()))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Text, E> {
        Ok(Text::Plain(v.to_string()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Text, E> {
        Ok(Text::Plain(v.to_string()))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Text, E> {
        Ok(Text::Plain(v.to_string()))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Text, A::Error> {
        if !self.languages {
            return Err(de::Error::invalid_type(Unexpected::Map, &self));
        }
        let mut all = IndexMap::new();
        while let Some(code) = map.next_key::<String>()? {
            let text = map.next_value_seed(Reader { languages: false })?;
            if all.contains_key(&code) {
                return Err(de::Error::custom(format!(
                    "the language `{code}` is there twice"
                )));
            }
            all.insert(code, text.get("").to_string());
        }
        Ok(Text::Languages(all))
    }
}

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Reader { languages: true })
    }
}

/// The first text of a recipe file that cannot be read, and why: the reader of the whole file knows only its line.
pub(crate) fn unreadable(yaml: &str) -> Option<(String, String)> {
    let v: serde_yaml::Value = serde_yaml::from_str(yaml).ok()?;
    let bad = |of: &serde_yaml::Value, key: &str| {
        let e = serde_yaml::from_value::<Text>(of.get(key)?.clone()).err()?;
        Some(e.to_string())
    };
    for key in ["title", "doc"] {
        if let Some(why) = bad(&v, key) {
            return Some((key.into(), why));
        }
    }
    let lists = [
        ("stages", "stage", "id"),
        ("params", "param", "name"),
        ("nodes", "node", "id"),
    ];
    for (list, what, name) in lists {
        for one in v
            .get(list)
            .and_then(|l| l.as_sequence())
            .into_iter()
            .flatten()
        {
            let name = one.get(name).and_then(|n| n.as_str()).unwrap_or("?");
            for key in ["title", "doc"] {
                if let Some(why) = bad(one, key) {
                    return Some((format!("{what} `{name}`, {key}"), why));
                }
            }
            let titles = one.get("value_titles").filter(|_| list == "params");
            let values = titles
                .and_then(|t| t.as_mapping())
                .into_iter()
                .flat_map(|m| m.keys());
            for value in values.filter_map(|k| k.as_str()) {
                if let Some(why) = titles.and_then(|t| bad(t, value)) {
                    return Some((format!("{what} `{name}`, title of `{value}`"), why));
                }
            }
        }
    }
    None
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
        // every other text is a title
        let most = if at.ends_with("doc") { DOC } else { TITLE };
        if let Some(why) = t.and_then(|t| t.problem(most)) {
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
    for p in r.inputs.iter().chain(&r.outputs) {
        text(format!("port `{}`, title", p.name), p.title.as_ref());
    }
    for (service, models) in &r.service_models {
        for m in models {
            text(format!("model of `{service}`, title"), m.title.as_ref());
            text(format!("model of `{service}`, doc"), m.doc.as_ref());
        }
    }
    for (name, t) in &r.types {
        text(format!("type `{name}`, title"), Some(&t.title));
        text(format!("type `{name}`, doc"), Some(&t.doc));
        text(format!("type `{name}`, format"), t.format.as_ref());
        text(format!("type `{name}`, many"), t.many.as_ref());
        for f in &t.fields {
            text(
                format!("type `{name}`, field `{}`, doc", f.name),
                Some(&f.doc),
            );
        }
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
    let defaults = r.params.iter().map(|d| (d.name.clone(), d.default.clone()));
    let defaults: BTreeMap<_, _> = defaults.collect();
    let called: BTreeSet<&str> = r
        .nodes
        .iter()
        .flat_map(|n| {
            let own = match &n.kind {
                NodeKind::Service { service, .. } => Some(service.as_str()),
                NodeKind::Transform { .. } => None,
            };
            own.into_iter().chain(n.uses.iter().map(String::as_str))
        })
        .collect();
    for (service, models) in &r.service_models {
        let mut bad = |why: String| {
            errs.push(CheckError::BadServiceModel {
                service: service.clone(),
                why,
            })
        };
        if !called.contains(service.as_str()) {
            bad("no step calls this service".into());
        }
        for m in models {
            if m.model.is_none() && m.title.is_none() {
                bad("it needs a `model` or a `title`".into());
            }
            let blank = |s: &Option<String>| s.as_ref().is_some_and(|s| s.trim().is_empty());
            if blank(&m.model) || blank(&m.licence) {
                bad("its `model` or `licence` is empty".into());
            }
            if let Some(why) = when_problem(&m.when, &defaults) {
                bad(why);
            }
        }
    }
    let known = |t: &str| serde_yaml::from_str::<crate::ports::PortType>(t).is_ok();
    for t in r.types.keys().filter(|t| !known(t)) {
        errs.push(CheckError::UnknownType(t.clone()));
    }
    for p in &r.params {
        if let Some(why) = p.when_problem(&defaults) {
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
