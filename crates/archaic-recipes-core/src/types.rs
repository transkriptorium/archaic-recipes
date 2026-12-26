//! What a port type is, in words: what travels between the steps, its format and what one item holds. No run reads it.
use crate::ports::PortType;
use crate::recipe::Recipe;
use crate::words::Text;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;

/// One type of `types.yaml`, or of a recipe's `types:`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TypeWords {
    pub title: Text,
    pub doc: Text,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Text>,
    /// How many there are of it: one per page, a list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub many: Option<Text>,
    /// What one item holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Field>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    /// As in the data.
    pub name: String,
    pub doc: Text,
}

static TYPES: LazyLock<BTreeMap<String, TypeWords>> = LazyLock::new(|| {
    serde_yaml::from_str(include_str!("types.yaml"))
        .expect("types.yaml is this crate's own, and tested")
});

impl PortType {
    /// As a recipe writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Layout => "layout",
            Self::PeroResult => "pero_result",
            Self::Alto => "alto",
            Self::Doc => "doc",
            Self::Json => "json",
            Self::Text => "text",
            Self::Pool => "pool",
            Self::Tsdo => "tsdo",
            Self::Files => "files",
            Self::File => "file",
        }
    }
}

impl Recipe {
    /// What this type is: in the recipe's own words where it has them, else in the engine's.
    pub fn about(&self, t: PortType) -> &TypeWords {
        self.types.get(t.name()).unwrap_or_else(|| &TYPES[t.name()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_type_has_words_in_both_languages_under_its_own_name() {
        use PortType::*;
        let all = [
            Image, Layout, PeroResult, Alto, Doc, Json, Text, Pool, Tsdo, Files, File,
        ];
        assert_eq!(TYPES.len(), all.len());
        for t in all {
            assert_eq!(serde_json::to_value(t).unwrap(), t.name());
            let w = &TYPES[t.name()];
            let texts = [&w.title, &w.doc]
                .into_iter()
                .chain(&w.format)
                .chain(&w.many);
            for x in texts.chain(w.fields.iter().map(|f| &f.doc)) {
                assert!(
                    !x.get("en").is_empty() && !x.get("es").is_empty(),
                    "{t:?}: {x:?}"
                );
            }
        }
    }
}
