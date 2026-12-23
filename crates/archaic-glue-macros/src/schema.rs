//! `params.schema.json`: the few forms a param can have. What is not here is refused when the function is compiled, so that no call can meet a schema
//! that says more than is checked.
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Number,
    Integer,
    Text,
    Flag,
}

#[derive(Debug, PartialEq)]
pub struct Param {
    pub name: String,
    pub doc: String,
    pub kind: Kind,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub one_of: Vec<String>,
    pub required: bool,
    /// As JSON.
    pub default: Option<String>,
}

fn only(m: &Map<String, Value>, at: &str, known: &[&str]) -> Result<(), String> {
    match m.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err(format!("{at}`{k}` is not one of {}", known.join(", "))),
        None => Ok(()),
    }
}

pub fn read(text: &str) -> Result<Vec<Param>, String> {
    let all: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let all = all.as_object().ok_or("it is not an object")?;
    let known = [
        "$schema",
        "title",
        "description",
        "type",
        "additionalProperties",
        "properties",
        "required",
    ];
    only(all, "", &known)?;
    if all.get("type") != Some(&"object".into()) {
        return Err("it needs \"type\": \"object\"".into());
    }
    if all.get("additionalProperties") != Some(&false.into()) {
        return Err(
            "it needs \"additionalProperties\": false, so that a wrong name is no silent default"
                .into(),
        );
    }
    let none = Map::new();
    let props = match all.get("properties") {
        Some(p) => p.as_object().ok_or("`properties` is not an object")?,
        None => &none,
    };
    let required: Vec<String> = match all.get("required") {
        Some(r) => {
            serde_json::from_value(r.clone()).map_err(|_| "`required` is not a list of names")?
        }
        None => vec![],
    };
    if let Some(r) = required.iter().find(|r| !props.contains_key(*r)) {
        return Err(format!("`{r}` is required and not declared"));
    }
    props
        .iter()
        .map(|(n, p)| param(n, p, required.contains(n)).map_err(|e| format!("`{n}`: {e}")))
        .collect()
}

fn param(name: &str, p: &Value, required: bool) -> Result<Param, String> {
    let good = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    if !name.starts_with(|c: char| c.is_ascii_lowercase()) || !name.chars().all(good) {
        return Err("a param's name is a small letter and then small letters, digits and _".into());
    }
    let p = p.as_object().ok_or("it is not an object")?;
    let bounds = ["minimum", "maximum"];
    let (kind, more): (_, &[&str]) = match p.get("type").and_then(Value::as_str) {
        Some("number") => (Kind::Number, &bounds),
        Some("integer") => (Kind::Integer, &bounds),
        Some("string") => (Kind::Text, &["enum"]),
        Some("boolean") => (Kind::Flag, &[]),
        _ => return Err("its `type` must be number, integer, string or boolean".into()),
    };
    let known = [&["type", "title", "description", "default"], more].concat();
    only(p, "", &known)?;
    let bound = |k: &str| match p.get(k) {
        Some(v) => v.as_f64().map(Some).ok_or(format!("`{k}` is not a number")),
        None => Ok(None),
    };
    let (min, max) = (bound("minimum")?, bound("maximum")?);
    if min.zip(max).is_some_and(|(a, b)| a > b) {
        return Err("`minimum` is above `maximum`".into());
    }
    let one_of: Vec<String> = match p.get("enum") {
        Some(e) => {
            serde_json::from_value(e.clone()).map_err(|_| "`enum` is not a list of texts")?
        }
        None => vec![],
    };
    if p.contains_key("enum") && one_of.is_empty() {
        return Err("`enum` has no values".into());
    }
    if let Some(d) = p.get("default") {
        let fits = match kind {
            Kind::Number => d.is_number(),
            Kind::Integer => d.is_i64(),
            Kind::Text => d
                .as_str()
                .is_some_and(|d| one_of.is_empty() || one_of.iter().any(|o| o == d)),
            Kind::Flag => d.is_boolean(),
        };
        let v = d.as_f64();
        let below = min.zip(v).is_some_and(|(m, v)| v < m);
        let above = max.zip(v).is_some_and(|(m, v)| v > m);
        if !fits || below || above {
            return Err("its `default` is not one of its own values".into());
        }
        if required {
            return Err("it has a `default` and is `required`: one of the two".into());
        }
    }
    Ok(Param {
        name: name.into(),
        doc: p
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        kind,
        min,
        max,
        one_of,
        required,
        default: p.get("default").map(Value::to_string),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one(p: Value) -> Result<Vec<Param>, String> {
        let s = json!({"type": "object", "additionalProperties": false, "properties": {"a": p}});
        read(&s.to_string())
    }

    #[test]
    fn a_schema_is_read_or_refused_in_words() {
        let p = one(
            json!({"type": "number", "minimum": 0, "maximum": 1, "default": 0.5, "description": "d"}),
        );
        let p = &p.unwrap()[0];
        assert_eq!(
            (p.kind, p.min, p.max, p.required),
            (Kind::Number, Some(0.0), Some(1.0), false)
        );
        assert_eq!((p.default.as_deref(), p.doc.as_str()), (Some("0.5"), "d"));
        assert_eq!(
            one(json!({"type": "string", "enum": ["x", "y"]})).unwrap()[0].one_of,
            ["x", "y"]
        );
        for (bad, why) in [
            (json!({}), "`type` must be"),
            (json!({"type": "array"}), "`type` must be"),
            (json!({"type": ["number", "null"]}), "`type` must be"),
            (
                json!({"type": "number", "multipleOf": 2}),
                "`multipleOf` is not one of",
            ),
            (
                json!({"type": "string", "pattern": "("}),
                "`pattern` is not one of",
            ),
            (
                json!({"type": "boolean", "minimum": 1}),
                "`minimum` is not one of",
            ),
            (json!({"type": "number", "minimum": "0"}), "not a number"),
            (
                json!({"type": "number", "minimum": 2, "maximum": 1}),
                "above",
            ),
            (json!({"type": "integer", "default": 0.5}), "`default`"),
            (
                json!({"type": "number", "maximum": 1, "default": 2}),
                "`default`",
            ),
            (
                json!({"type": "string", "enum": ["x"], "default": "y"}),
                "`default`",
            ),
            (json!({"type": "string", "enum": []}), "no values"),
        ] {
            let e = one(bad.clone()).unwrap_err();
            assert!(e.starts_with("`a`: ") && e.contains(why), "{bad}: {e}");
        }
        for (bad, why) in [
            ("{", "EOF"),
            ("[]", "not an object"),
            ("{}", "\"type\": \"object\""),
            (r#"{"type": "object"}"#, "\"additionalProperties\": false"),
            (
                r##"{"type": "object", "additionalProperties": false, "$ref": "#/x"}"##,
                "`$ref`",
            ),
            (
                r#"{"type": "object", "additionalProperties": false, "required": ["b"]}"#,
                "`b` is required",
            ),
            (
                r#"{"type": "object", "additionalProperties": false, "properties": {"A-b": {"type": "number"}}}"#,
                "small letter",
            ),
        ] {
            let e = read(bad).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
    }
}
