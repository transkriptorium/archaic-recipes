use crate::tree::{self, AltoTree};
use archaic_recipes_core::LayoutRegion;
use bytes::Bytes;
use serde_json::Value as Json;
use std::sync::{Arc, Mutex, Weak};

/// A page document between nodes; Stage 4 adds the TSDO page.
#[derive(Debug, Clone)]
pub enum Doc {
    Alto(Arc<AltoTree>),
}

/// What flows along a wire; cloning shares the payload.
#[derive(Debug, Clone)]
pub enum Value {
    Image(Arc<Bytes>),
    Layout(Arc<Vec<LayoutRegion>>),
    PeroResult(Arc<Json>),
    /// An ALTO string, until every transform reads and writes `Doc`.
    Alto(Arc<String>),
    Doc(Arc<Doc>),
    Json(Arc<Json>),
    Text(Arc<String>),
}

/// Trees parsed from `Value::Alto` strings, kept while their string lives, so the consumers of one wire share one parse.
/// shortcut: a process-wide list scanned per call; goes away with `Value::Alto`.
static PARSED: Mutex<Vec<(Weak<String>, Arc<AltoTree>)>> = Mutex::new(Vec::new());

impl Value {
    /// JSON form of a structured value (LayoutRegion has no Serialize; transforms is not ours to edit here).
    /// A document has none: it reaches a service only as text.
    pub fn to_json(&self) -> Option<Json> {
        match self {
            Value::Layout(l) => Some(Json::Array(
                l.iter()
                    .map(
                        |r| serde_json::json!({"label": r.label, "score": r.score, "bbox": r.bbox}),
                    )
                    .collect(),
            )),
            Value::PeroResult(j) | Value::Json(j) => Some((**j).clone()),
            _ => None,
        }
    }

    /// The document's tree: a `Doc`'s own, or an ALTO string's, parsed on first use and shared after.
    pub fn as_tree(&self) -> Result<Arc<AltoTree>, String> {
        match self {
            Value::Doc(d) => match &**d {
                Doc::Alto(t) => Ok(t.clone()),
            },
            Value::Alto(s) => {
                let mut parsed = PARSED.lock().unwrap_or_else(|e| e.into_inner());
                parsed.retain(|(w, _)| w.strong_count() > 0);
                if let Some((_, t)) = parsed.iter().find(|(w, _)| w.as_ptr() == Arc::as_ptr(s)) {
                    return Ok(t.clone());
                }
                let t = Arc::new(tree::parse(s)?);
                parsed.push((Arc::downgrade(s), t.clone()));
                Ok(t)
            }
            _ => Err("not a document".into()),
        }
    }

    /// The ALTO XML of a document value, as the writers store it.
    pub fn alto_xml(&self) -> Option<String> {
        match self {
            Value::Alto(s) => Some((**s).clone()),
            Value::Doc(d) => match &**d {
                Doc::Alto(t) => {
                    let mut out = String::new();
                    tree::ser(t, &mut out);
                    Some(out)
                }
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_alto_string_parses_once_and_shares() {
        let v = Value::Alto(Arc::new("<alto><Layout/></alto>".into()));
        let (a, b) = (v.clone(), v);
        let (ta, tb) = (a.as_tree().unwrap(), b.as_tree().unwrap());
        // one tree for both consumers is one parse
        assert!(Arc::ptr_eq(&ta, &tb));
        assert_eq!(ta.kids[0].name, "Layout");
        // a different string with the same text is a different document
        let c = Value::Alto(Arc::new("<alto><Layout/></alto>".into()));
        assert!(!Arc::ptr_eq(&ta, &c.as_tree().unwrap()));
    }

    #[test]
    fn doc_clone_shares_the_tree() {
        let v = Value::Doc(Arc::new(Doc::Alto(Arc::new(AltoTree::new("alto")))));
        assert!(Arc::ptr_eq(
            &v.as_tree().unwrap(),
            &v.clone().as_tree().unwrap()
        ));
        assert_eq!(v.alto_xml().as_deref(), Some("<alto/>"));
        assert!(v.to_json().is_none());
    }
}
