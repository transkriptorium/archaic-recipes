//! The params of a call, held against what `params.schema.json` says. `params!` reads that file when the function is compiled and leaves these rules, so
//! a call never meets a schema that can't be used.
use crate::GlueError;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Number,
    Integer,
    Text,
    Flag,
}

/// One param.
#[derive(Debug)]
pub struct Rule {
    pub name: &'static str,
    pub kind: Kind,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// The texts it may be; any without them.
    pub one_of: &'static [&'static str],
    pub required: bool,
    /// As JSON.
    pub default: Option<&'static str>,
}

/// The type `params!` makes.
pub trait Params: serde::de::DeserializeOwned {
    /// The file as it is.
    const SCHEMA: &'static str;
    const RULES: &'static [Rule];
}

fn bad(field: &str, message: impl ToString) -> GlueError {
    GlueError::Params {
        field: format!("/{field}"),
        message: message.to_string(),
    }
}

impl Rule {
    fn check(&self, v: &Value) -> Result<(), String> {
        let want = match self.kind {
            Kind::Number if v.is_number() => None,
            Kind::Integer if v.is_i64() => None,
            Kind::Text if v.is_string() => None,
            Kind::Flag if v.is_boolean() => None,
            Kind::Number => Some("a number"),
            Kind::Integer => Some("a whole number of at most 64 bits"),
            Kind::Text => Some("a text"),
            Kind::Flag => Some("true or false"),
        };
        if let Some(want) = want {
            return Err(format!("{v} is not {want}"));
        }
        let n = v.as_f64();
        if let Some((n, min)) = n.zip(self.min).filter(|(n, min)| n < min) {
            return Err(format!("{n} is below the minimum of {min}"));
        }
        if let Some((n, max)) = n.zip(self.max).filter(|(n, max)| n > max) {
            return Err(format!("{n} is above the maximum of {max}"));
        }
        let word = v.as_str().filter(|_| !self.one_of.is_empty());
        if word.is_some_and(|w| !self.one_of.contains(&w)) {
            return Err(format!("{v} is not one of {}", self.one_of.join(", ")));
        }
        Ok(())
    }
}

/// The params of a call: the first thing that is wrong with them, or the type with its defaults filled in.
pub fn read<P: Params>(json: &[u8]) -> Result<P, GlueError> {
    let json = if json.is_empty() { b"{}" } else { json };
    let mut given: Map<String, Value> = serde_json::from_slice(json).map_err(|e| bad("", e))?;
    if let Some(k) = given.keys().find(|k| P::RULES.iter().all(|r| r.name != *k)) {
        return Err(bad("", format!("there is no param `{k}`")));
    }
    for r in P::RULES {
        match (given.get(r.name), r.default) {
            (Some(v), _) => r.check(v).map_err(|e| bad(r.name, e))?,
            (None, Some(d)) => {
                let d = serde_json::from_str(d).map_err(|e| bad(r.name, e))?;
                given.insert(r.name.into(), d);
            }
            (None, None) if r.required => {
                return Err(bad("", format!("the param `{}` is missing", r.name)));
            }
            (None, None) => {}
        }
    }
    serde_json::from_value(Value::Object(given)).map_err(|e| bad("", e))
}
