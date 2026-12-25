//! `params.schema.json`: the few forms a param can have. What is not here is refused when the function is compiled, so that no call can meet a schema
//! that says more than is checked.
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, Visitor};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Number(Option<f64>, Option<f64>),
    Integer(Option<i64>, Option<i64>),
    Text(Vec<String>),
    Flag,
}

#[derive(Debug, PartialEq)]
pub struct Param {
    pub name: String,
    pub doc: String,
    pub kind: Kind,
    pub required: bool,
    /// As JSON.
    pub default: Option<String>,
}

/// An object in which no key stands twice, nor in the objects this many levels below it.
struct Once(u8);

impl<'de> DeserializeSeed<'de> for Once {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Once {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "an object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(k) = a.next_key::<String>()? {
            // the schema, its `properties`, and each of them
            let v = match self.0 {
                2 if k == "properties" => a.next_value_seed(Once(1))?,
                1 => a.next_value_seed(Once(0))?,
                _ => a.next_value()?,
            };
            if out.insert(k.clone(), v).is_some() {
                return Err(A::Error::custom(format!("`{k}` is there twice")));
            }
        }
        Ok(out.into())
    }
}

/// Words for people: a title, what it is for, and the same in Spanish under `x-es`, as every step declares its parameters.
const WORDS: [&str; 3] = ["title", "description", "x-es"];

/// `more`: what only some have, what a number counts (`x-unit`) or a word for each value of an `enum` (`x-values`); also in Spanish.
fn words(m: &Map<String, Value>, more: &[&str], values: &[String]) -> Result<(), String> {
    for (k, most) in [("title", 200), ("description", 2000), ("x-unit", 200)] {
        match m.get(k) {
            Some(Value::String(t)) if t.chars().count() > most => {
                return Err(format!("`{k}` has more than {most} characters"));
            }
            None | Some(Value::String(_)) => {}
            Some(_) => return Err(format!("`{k}` is not a text")),
        }
    }
    match m.get("x-values") {
        None => {}
        Some(Value::Object(of)) => {
            let named = |e| format!("`x-values`: {e}");
            let values: Vec<&str> = values.iter().map(String::as_str).collect();
            only(of, &values).map_err(named)?;
            if let Some((k, _)) = of.iter().find(|(_, w)| !w.is_string()) {
                return Err(named(format!("`{k}` is not a text")));
            }
        }
        Some(_) => return Err("`x-values` is not an object".into()),
    }
    match m.get("x-es") {
        None => Ok(()),
        Some(Value::Object(es)) => {
            let named = |e| format!("`x-es`: {e}");
            only(es, &[&WORDS[..2], more].concat()).map_err(named)?;
            words(es, more, values).map_err(named)
        }
        Some(_) => Err("`x-es` is not an object".into()),
    }
}

fn only(m: &Map<String, Value>, known: &[&str]) -> Result<(), String> {
    match m.keys().find(|k| !known.contains(&k.as_str())) {
        Some(k) => Err(format!("`{k}` is not one of {}", known.join(", "))),
        None => Ok(()),
    }
}

pub fn read(text: &str) -> Result<Vec<Param>, String> {
    let mut json = serde_json::Deserializer::from_str(text);
    let all = Once(2).deserialize(&mut json).map_err(|e| e.to_string())?;
    json.end().map_err(|e| e.to_string())?;
    let all = all.as_object().ok_or("it is not an object")?;
    let known = [
        "$schema",
        WORDS[0],
        WORDS[1],
        WORDS[2],
        "x-for",
        "type",
        "additionalProperties",
        "properties",
        "required",
    ];
    only(all, &known)?;
    words(all, &[], &[])?;
    // which kinds there are is for the host to say
    let plain = |w: &str| (1..=40).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_lowercase());
    if all
        .get("x-for")
        .is_some_and(|w| !w.as_str().is_some_and(plain))
    {
        return Err("`x-for` is not a plain word of small letters, 40 at most".into());
    }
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
    let ty = p.get("type").and_then(Value::as_str);
    let (more, said): (&[&str], &[&str]) = match ty {
        Some("number" | "integer") => (&bounds, &["x-unit"]),
        Some("string") => (&["enum"], &["x-values"]),
        Some("boolean") => (&[], &[]),
        _ => return Err("its `type` must be number, integer, string or boolean".into()),
    };
    let known = [&["type", "default"], &WORDS[..], more, said].concat();
    only(p, &known)?;
    let one_of: Vec<String> = match p.get("enum") {
        Some(e) => {
            serde_json::from_value(e.clone()).map_err(|_| "`enum` is not a list of texts")?
        }
        None => vec![],
    };
    words(p, said, &one_of)?;
    let default = p.get("default");
    let kind = match ty {
        Some("number") => {
            let of = |k: &str| bound(p, k, number, "a number that can be held exactly");
            let (min, max) = (of("minimum")?, of("maximum")?);
            fits(default.map(number), min, max)?;
            Kind::Number(min, max)
        }
        Some("integer") => {
            let of = |k: &str| bound(p, k, whole, "a whole number of at most 64 bits");
            let (min, max) = (of("minimum")?, of("maximum")?);
            fits(default.map(whole), min, max)?;
            Kind::Integer(min, max)
        }
        Some("string") => {
            if p.contains_key("enum") && one_of.is_empty() {
                return Err("`enum` has no values".into());
            }
            let known = |t: &str| one_of.is_empty() || one_of.iter().any(|o| o == t);
            if default.is_some_and(|d| !d.as_str().is_some_and(known)) {
                return Err(NOT_ITS_OWN.into());
            }
            Kind::Text(one_of)
        }
        _ if default.is_some_and(|d| !d.is_boolean()) => return Err(NOT_ITS_OWN.into()),
        _ => Kind::Flag,
    };
    if required && default.is_some() {
        return Err("it has a `default` and is `required`: one of the two".into());
    }
    Ok(Param {
        name: name.into(),
        doc: p
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        kind,
        required,
        default: default.map(Value::to_string),
    })
}

const NOT_ITS_OWN: &str = "its `default` is not one of its own values";

/// A number, if a float holds it exactly as it is written, for whole ones.
fn number(v: &Value) -> Option<f64> {
    let n = v.as_i64().map(i128::from).or(v.as_u64().map(i128::from));
    v.as_f64().filter(|f| n.is_none_or(|n| *f as i128 == n))
}

/// A whole number, also when it is written `1.0`.
fn whole(v: &Value) -> Option<i64> {
    let float = v
        .as_f64()
        .filter(|f| v.is_f64() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_992.0);
    v.as_i64().or(float.map(|f| f as i64))
}

fn bound<T>(
    p: &Map<String, Value>,
    k: &str,
    of: impl Fn(&Value) -> Option<T>,
    what: &str,
) -> Result<Option<T>, String> {
    match p.get(k) {
        Some(v) => of(v).map(Some).ok_or(format!("`{k}` is not {what}")),
        None => Ok(None),
    }
}

/// `default`: none, or what it is as a value of this type.
fn fits<T: PartialOrd>(
    default: Option<Option<T>>,
    min: Option<T>,
    max: Option<T>,
) -> Result<(), String> {
    if min.as_ref().zip(max.as_ref()).is_some_and(|(a, b)| a > b) {
        return Err("`minimum` is above `maximum`".into());
    }
    match default {
        None => Ok(()),
        Some(Some(d)) if min.is_none_or(|m| d >= m) && max.is_none_or(|m| d <= m) => Ok(()),
        Some(_) => Err(NOT_ITS_OWN.into()),
    }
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
    fn words_for_people_are_texts_in_two_languages() {
        let es = json!({"title": "Límite", "description": "Lo que no llega se quita."});
        let p = json!({"type": "number", "title": "Limit", "description": "What is below is taken away.", "x-es": es});
        assert_eq!(
            one(p.clone()).unwrap()[0].doc,
            "What is below is taken away."
        );
        let whole =
            json!({"type": "object", "additionalProperties": false, "title": "t", "x-es": es});
        assert_eq!(read(&whole.to_string()), Ok(vec![]));
        // what the function is for, by which a host puts it beside others: of the whole only
        let with = |what: Value| {
            let mut s = whole.clone();
            s["x-for"] = what;
            read(&s.to_string())
        };
        assert_eq!(with(json!("reading")), Ok(vec![]));
        for bad in [
            json!(1),
            json!(""),
            json!("two words"),
            json!("x".repeat(41)),
        ] {
            let why = with(bad).unwrap_err();
            assert!(why.starts_with("`x-for` is not a plain word"), "{why}");
        }
        assert!(one(json!({"type": "number", "x-for": "reading"})).is_err());
        for (key, bad, why) in [
            ("title", json!(1), "`title` is not a text"),
            ("title", json!("x".repeat(201)), "`title` has more than 200"),
            (
                "description",
                json!("é".repeat(2001)),
                "`description` has more than 2000",
            ),
            ("x-es", json!("t"), "`x-es` is not an object"),
            (
                "x-es",
                json!({"title": ["t"]}),
                "`x-es`: `title` is not a text",
            ),
            ("x-es", json!({"x-es": {}}), "`x-es`: `x-es` is not one of"),
            (
                "x-es",
                json!({"default": 1}),
                "`x-es`: `default` is not one of",
            ),
            ("x-fr", json!({}), "`x-fr` is not one of"),
        ] {
            let mut p = p.clone();
            p[key] = bad;
            let e = one(p).unwrap_err();
            assert!(e.contains(why), "{key}: {e}");
        }
    }

    #[test]
    fn a_unit_and_words_for_the_values_are_taken_too() {
        let of =
            |unit: Value| json!({"type": "number", "x-unit": unit, "x-es": {"x-unit": "líneas"}});
        assert!(one(of(json!("lines"))).is_ok());
        assert_eq!(
            one(of(json!(1))).unwrap_err(),
            "`a`: `x-unit` is not a text"
        );
        let list = |words: Value| {
            let es = json!({"x-values": {"a": "uno", "b": "dos"}});
            one(json!({"type": "string", "enum": ["a", "b"], "x-values": words, "x-es": es}))
        };
        assert!(list(json!({"a": "one", "b": "two"})).is_ok());
        for (bad, why) in [
            (json!("one"), "`x-values` is not an object"),
            (json!({"a": 1}), "`x-values`: `a` is not a text"),
            (json!({"c": "three"}), "`x-values`: `c` is not one of a, b"),
        ] {
            assert_eq!(list(bad).unwrap_err(), format!("`a`: {why}"));
        }
        // they are an option's: the schema itself has neither, and a unit is a number's
        let whole = json!({"type": "object", "additionalProperties": false, "x-unit": "lines"});
        assert!(read(&whole.to_string()).is_err());
        assert!(one(json!({"type": "boolean", "x-unit": "lines"})).is_err());
    }

    #[test]
    fn a_schema_is_read_or_refused_in_words() {
        let p = one(
            json!({"type": "number", "minimum": 0, "maximum": 1, "default": 0.5, "description": "d"}),
        );
        let p = &p.unwrap()[0];
        assert_eq!(
            (&p.kind, p.required),
            (&Kind::Number(Some(0.0), Some(1.0)), false)
        );
        assert_eq!((p.default.as_deref(), p.doc.as_str()), (Some("0.5"), "d"));
        let p = one(
            json!({"type": "integer", "minimum": 9_007_199_254_740_993_i64, "default": 9_007_199_254_740_993_i64}),
        );
        assert_eq!(
            p.unwrap()[0].kind,
            Kind::Integer(Some(9_007_199_254_740_993), None)
        );
        let p = one(json!({"type": "integer", "minimum": 1.0, "maximum": 2}));
        assert_eq!(p.unwrap()[0].kind, Kind::Integer(Some(1), Some(2)));
        let p = one(json!({"type": "string", "enum": ["x", "y"]}));
        assert_eq!(p.unwrap()[0].kind, Kind::Text(vec!["x".into(), "y".into()]));
        // every digit of a default
        let digits = r#"{"type": "object", "additionalProperties": false, "properties": {"a": {"type": "number", "default": 0.79808275730841213}}}"#;
        let want: f64 = "0.79808275730841213".parse().unwrap();
        assert_eq!(read(digits).unwrap()[0].default, Some(format!("{want:?}")));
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
                json!({"type": "number", "maximum": 9_007_199_254_740_993_i64}),
                "held exactly",
            ),
            (
                json!({"type": "integer", "maximum": 1.5}),
                "not a whole number",
            ),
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
            ("[]", "an object"),
            (
                r#"{"type": "object", "additionalProperties": false, "properties": {"a": {"type": "number", "minimum": 0, "minimum": 5}}}"#,
                "`minimum` is there twice",
            ),
            (
                r#"{"type": "object", "additionalProperties": false} x"#,
                "trailing",
            ),
            (
                r#"{"type": "object", "type": "object"}"#,
                "`type` is there twice",
            ),
            (
                r#"{"type": "object", "additionalProperties": false, "properties": {"a": {"type": "number"}, "a": {"type": "integer"}}}"#,
                "`a` is there twice",
            ),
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
