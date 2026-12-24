//! The params of a call, held against what `params.schema.json` says. `params!` reads that file when the function is compiled and leaves these rules, so
//! a call never meets a schema that can't be used.
use crate::call::Values;
use crate::{GlueError, json};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Number {
        min: Option<f64>,
        max: Option<f64>,
    },
    Integer {
        min: Option<i64>,
        max: Option<i64>,
    },
    /// Any text, or one of these.
    Text(&'static [&'static str]),
    Flag,
}

/// One param.
#[derive(Debug)]
pub struct Rule {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
    /// As JSON.
    pub default: Option<&'static str>,
}

/// The type `params!` makes.
pub trait Params: Sized {
    /// The file as it is.
    const SCHEMA: &'static str;
    const RULES: &'static [Rule];
    /// From values that keep the rules.
    fn read(values: &mut Values) -> Result<Self, GlueError>;
}

fn bad(field: &str, message: impl ToString) -> GlueError {
    GlueError::Params {
        field: format!("/{field}"),
        message: message.to_string(),
    }
}

fn within<T: PartialOrd + std::fmt::Display>(
    v: T,
    min: Option<T>,
    max: Option<T>,
) -> Result<(), String> {
    if let Some(min) = min.filter(|min| v < *min) {
        return Err(format!("{v} is below the minimum of {min}"));
    }
    match max.filter(|max| v > *max) {
        Some(max) => Err(format!("{v} is above the maximum of {max}")),
        None => Ok(()),
    }
}

impl Kind {
    /// The value as the function gets it.
    fn read(self, v: Value) -> Result<Value, String> {
        match self {
            Kind::Number { min, max } => {
                let n = v.as_f64().ok_or_else(|| format!("{v} is not a number"))?;
                if !json::is_float(&v) {
                    return Err(format!("{v} has more digits than a number can hold"));
                }
                within(n, min, max)?;
            }
            Kind::Integer { min, max } => {
                let n = json::whole(&v);
                let n = n.ok_or_else(|| format!("{v} is not a whole number of at most 64 bits"))?;
                within(n, min, max)?;
                return Ok(n.into());
            }
            Kind::Text(one_of) => {
                let t = v.as_str().ok_or_else(|| format!("{v} is not a text"))?;
                if !one_of.is_empty() && !one_of.contains(&t) {
                    return Err(format!("{v} is not one of {}", one_of.join(", ")));
                }
            }
            Kind::Flag if v.is_boolean() => {}
            Kind::Flag => return Err(format!("{v} is not true or false")),
        }
        Ok(v)
    }
}

/// The params of a call: the first thing that is wrong with them, or the type with its defaults filled in.
pub fn read<P: Params>(text: &[u8]) -> Result<P, GlueError> {
    let text = if text.is_empty() { b"{}" } else { text };
    let Value::Object(mut given) = json::read(text).map_err(|e| bad("", e))? else {
        return Err(bad("", "the params are not an object"));
    };
    // as text without spaces and escapes, so that it does not matter how they came
    let size = Value::Object(given.clone()).to_string().len();
    if size > crate::PARAMS_MAX {
        return Err(GlueError::TooLarge {
            limit_bytes: crate::PARAMS_MAX,
        });
    }
    let mut all = Map::new();
    for r in P::RULES {
        let v = match (given.remove(r.name), r.default) {
            (Some(v), _) => v,
            (None, Some(d)) => json::read(d.as_bytes()).map_err(|e| bad(r.name, e))?,
            (None, None) if r.required => {
                return Err(bad("", format!("the param `{}` is missing", r.name)));
            }
            (None, None) => continue,
        };
        let v = r.kind.read(v).map_err(|e| bad(r.name, e))?;
        all.insert(r.name.into(), v);
    }
    if let Some(k) = given.keys().next() {
        return Err(bad("", format!("there is no param `{k}`")));
    }
    let error = |field, message| GlueError::Params { field, message };
    P::read(&mut Values { all, error })
}
