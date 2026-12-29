//! Recipe parameters: declared in the recipe's `params:` block, given per run, substituted into the nodes.
use crate::recipe::{Node, Recipe};
use crate::words::Text;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamType {
    Bool,
    Int,
    Float,
    Enum,
    /// Any JSON value, optionally checked against the declaration's `schema`.
    Json,
}

/// Where an `enum`'s values come from when they are not written in the recipe: the models that fit a service, as the host that runs
/// the recipe reads them from its catalogue. A value is a model's source, name and exact version as one word (`mlflow:name@3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValuesFrom {
    /// The service whose models are offered.
    pub models_for: String,
    /// Only the models of this task: one service may serve more than one, and each step offers its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// One declared parameter: `{name, type, default, title?, values?, value_titles?, min?, max?, schema?, doc}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamDecl {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: ParamType,
    pub default: Value,
    /// What it is called for people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Text>,
    /// The allowed strings of an `enum`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    /// Instead of `values`: the models of a service. Any well-formed word is taken here; the host that runs the recipe says whether
    /// there is such a model. The default may be `null`: nobody has chosen yet. The recipe reads, composes and checks, and a run is
    /// refused (`Recipe::not_chosen`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values_from: Option<ValuesFrom>,
    /// What an `enum`'s values are called for people.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub value_titles: IndexMap<String, Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// A JSON Schema a `json` parameter's value (and default, unless null) must satisfy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
    #[serde(default)]
    pub doc: Text,
    /// When the parameter counts, written as a node's `when`. A statement for people and for programs that show the recipe: no run reads it, and the
    /// parameter can be set all the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ParamError {
    #[error("unknown parameter `{0}`")]
    Unknown(String),
    /// A model has to be chosen before the recipe runs.
    #[error("choose a model for `{name}`")]
    NotChosen { name: String },
    #[error("parameter `{name}` must be {want}, got {got}")]
    WrongType {
        name: String,
        want: &'static str,
        got: String,
    },
    #[error("parameter `{name}` = {got} is out of range ({range})")]
    OutOfRange {
        name: String,
        got: String,
        range: String,
    },
    #[error("parameter `{name}` = {got} is not one of {values:?}")]
    NotInValues {
        name: String,
        got: String,
        values: Vec<String>,
    },
    #[error("parameter `{name}` breaks its schema at `{path}`: {why}")]
    Schema {
        name: String,
        path: String,
        why: String,
    },
    #[error("invalid parameter declaration `{name}`: {why}")]
    BadDecl { name: String, why: String },
    #[error("`--param` takes name=value, got `{0}`")]
    BadPair(String),
    #[error("node `{node}` sets header `{header}` in both `headers` and `headers_when`")]
    HeaderTwice { node: String, header: String },
    #[error("node `{node}` uses `${{params.{name}}}`, which the recipe does not declare")]
    Undeclared { node: String, name: String },
    #[error("node `{node}`: `${{params.}}` must be the whole value, got `{got}`")]
    NotWhole { node: String, got: String },
    #[error("node `{node}`: `when` must be a boolean parameter, got {got}")]
    BadWhen { node: String, got: String },
    #[error("node `{node}` is switched off but has no input to stand in for its output `{port}`")]
    NoBypass { node: String, port: String },
}

/// The values given for one run, by parameter name; anything not given takes its default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunParams(pub BTreeMap<String, Value>);

impl RunParams {
    pub fn set(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.0.insert(name.into(), value.into());
        self
    }

    /// `name=value` strings (the CLI's `--param`), each read as the type the recipe declares for it.
    pub fn from_pairs(recipe: &Recipe, pairs: &[String]) -> Result<Self, ParamError> {
        let mut out = BTreeMap::new();
        for p in pairs {
            let (name, raw) = p
                .split_once('=')
                .ok_or_else(|| ParamError::BadPair(p.clone()))?;
            let d = recipe
                .params
                .iter()
                .find(|d| d.name == name)
                .ok_or_else(|| ParamError::Unknown(name.into()))?;
            let wrong = |want| ParamError::WrongType {
                name: name.into(),
                want,
                got: format!("`{raw}`"),
            };
            let v = match d.ty {
                ParamType::Bool => Value::Bool(match raw {
                    "true" => true,
                    "false" => false,
                    _ => return Err(wrong("true or false")),
                }),
                ParamType::Int => {
                    Value::from(raw.parse::<i64>().map_err(|_| wrong("a whole number"))?)
                }
                ParamType::Float => Value::from(raw.parse::<f64>().map_err(|_| wrong("a number"))?),
                ParamType::Enum => Value::String(raw.into()),
                // `@file.json` reads a file, anything else is inline JSON
                ParamType::Json => {
                    let text = match raw.strip_prefix('@') {
                        Some(f) => {
                            std::fs::read_to_string(f).map_err(|e| ParamError::WrongType {
                                name: name.into(),
                                want: "a readable JSON file",
                                got: format!("`{f}`: {e}"),
                            })?
                        }
                        None => raw.into(),
                    };
                    serde_json::from_str(&text).map_err(|e| ParamError::WrongType {
                        name: name.into(),
                        want: "valid JSON",
                        got: e.to_string(),
                    })?
                }
            };
            out.insert(name.to_string(), v);
        }
        Ok(RunParams(out))
    }
}

fn show(v: &Value) -> String {
    v.to_string()
}

/// The first place where `v` breaks `schema`, as (JSON pointer, why); `(schema)` when the schema itself is not valid JSON Schema.
pub(crate) fn schema_error(schema: &Value, v: &Value) -> Option<(String, String)> {
    let validator = match jsonschema::validator_for(schema) {
        Ok(x) => x,
        Err(e) => return Some(("(schema)".into(), e.to_string())),
    };
    first_error(&validator, v)
}

fn first_error(validator: &jsonschema::Validator, v: &Value) -> Option<(String, String)> {
    let e = validator.iter_errors(v).next()?;
    let path = e.instance_path.to_string();
    Some((
        if path.is_empty() { "/".into() } else { path },
        e.to_string(),
    ))
}

/// Why a parameter's schema is not taken. It stands in a recipe's text, and a few keywords can make 1 KB of it cost seconds and gigabytes: references that
/// double at each level, and patterns, which are compiled up to a size and tried up to a number of steps, each one anew.
fn unsound(schema: &Value, default: &Value) -> Option<String> {
    const DEEP: usize = 32;
    const LARGE: usize = 5000;
    const WORK: usize = 4_000_000;
    /// What a value is: a schema, a map from names to schemas, or data, where no word is a keyword.
    #[derive(Clone, Copy)]
    enum Is {
        Schema,
        Names,
        Data,
    }
    let (mut n, mut next) = (0, vec![(schema, 0, Is::Schema)]);
    while let Some((v, depth, is)) = next.pop() {
        n += 1;
        if depth > DEEP {
            return Some(format!("it is nested too deep, {DEEP} levels are the most"));
        }
        if n > LARGE {
            return Some(format!("it is too large, {LARGE} values are the most"));
        }
        let children = match v {
            Value::Object(m) => m.iter().map(|(k, v)| (Some(k.as_str()), v)).collect(),
            Value::Array(a) => a.iter().map(|v| (None, v)).collect(),
            _ => vec![],
        };
        for (k, v) in children {
            let of = match (is, k) {
                (Is::Data, _) => Is::Data,
                (Is::Names, _) | (Is::Schema, None) => Is::Schema,
                (Is::Schema, Some(k)) => match k {
                    "$ref" | "$dynamicRef" | "$recursiveRef" => {
                        return Some(format!("`{k}` is not taken, write what it refers to"));
                    }
                    "pattern" | "patternProperties" => {
                        return Some(format!(
                            "`{k}` is not taken, `enum` can list what is allowed"
                        ));
                    }
                    "format" if v == "regex" || v == "uri-template" => {
                        return Some(format!("`format` {v} is not taken"));
                    }
                    "properties" | "$defs" | "definitions" | "dependentSchemas"
                    | "dependencies" => Is::Names,
                    "enum" | "const" | "default" | "examples" => Is::Data,
                    _ => Is::Schema,
                },
            };
            next.push((v, depth + 1, of));
        }
    }
    // each part of the schema can be held against each value
    let (mut held, mut next) = (0, vec![default]);
    while let Some(v) = next.pop() {
        held += 1;
        match v {
            Value::Object(m) => next.extend(m.values()),
            Value::Array(a) => next.extend(a),
            Value::String(s) => held += s.len() / 64,
            _ => {}
        }
    }
    (n * held > WORK).then(|| "it is too large for a default of this size".to_owned())
}

/// The declaration's schema, compiled; a schema that is not valid JSON Schema is an error.
fn compile(d: &ParamDecl) -> Result<Option<jsonschema::Validator>, ParamError> {
    let bad = |why: String| ParamError::Schema {
        name: d.name.clone(),
        path: "(schema)".into(),
        why,
    };
    let Some(s) = &d.schema else {
        return Ok(None);
    };
    if let Some(why) = unsound(s, &d.default) {
        return Err(bad(why));
    }
    let v = jsonschema::validator_for(s);
    v.map(Some).map_err(|e| bad(e.to_string()))
}

/// A value checked against its declaration; ints and floats come back in the declared type.
fn check_value(d: &ParamDecl, v: &Value) -> Result<Value, ParamError> {
    let wrong = |want| ParamError::WrongType {
        name: d.name.clone(),
        want,
        got: show(v),
    };
    let num = match d.ty {
        ParamType::Bool => {
            return v
                .as_bool()
                .map(Value::Bool)
                .ok_or_else(|| wrong("true or false"));
        }
        ParamType::Enum => {
            if d.values_from.is_some() && v.is_null() {
                return Ok(Value::Null);
            }
            let s = v.as_str().ok_or_else(|| wrong("a string"))?;
            if d.values_from.is_some() {
                let word = !s.is_empty()
                    && s.len() <= 300
                    && !s.contains(|c: char| c.is_whitespace() || c.is_control());
                return if word {
                    Ok(v.clone())
                } else {
                    Err(wrong(
                        "a model's name and version as one word, such as `mlflow:name@3`",
                    ))
                };
            }
            let values = d.values.clone().unwrap_or_default();
            return if values.iter().any(|x| x == s) {
                Ok(v.clone())
            } else {
                Err(ParamError::NotInValues {
                    name: d.name.clone(),
                    got: s.into(),
                    values,
                })
            };
        }
        ParamType::Json => {
            if let Some((path, why)) = compile(d)?.and_then(|s| first_error(&s, v)) {
                return Err(ParamError::Schema {
                    name: d.name.clone(),
                    path,
                    why,
                });
            }
            return Ok(v.clone());
        }
        ParamType::Int => v.as_i64().ok_or_else(|| wrong("a whole number"))? as f64,
        ParamType::Float => v.as_f64().ok_or_else(|| wrong("a number"))?,
    };
    if d.min.is_some_and(|m| num < m) || d.max.is_some_and(|m| num > m) {
        let range = format!(
            "{}..{}",
            d.min.map_or("-inf".into(), |m| m.to_string()),
            d.max.map_or("inf".into(), |m| m.to_string())
        );
        return Err(ParamError::OutOfRange {
            name: d.name.clone(),
            got: show(v),
            range,
        });
    }
    Ok(match d.ty {
        ParamType::Int => Value::from(num as i64),
        _ => Value::from(num),
    })
}

/// Puts the values in the place of every `${params.<name>}`; what can't be replaced stays, and is told in `errs`.
fn substitute(
    v: &mut Value,
    node: &str,
    vals: &BTreeMap<String, Value>,
    errs: &mut Vec<ParamError>,
) {
    match v {
        Value::String(s) if s.contains("${params.") => {
            let name = s
                .strip_prefix("${params.")
                .and_then(|r| r.strip_suffix('}'))
                .filter(|n| !n.contains(['$', '{', '}']));
            match name.map(|n| (n, vals.get(n))) {
                Some((_, Some(value))) => *v = value.clone(),
                Some((name, None)) => errs.push(ParamError::Undeclared {
                    node: node.into(),
                    name: name.into(),
                }),
                None => errs.push(ParamError::NotWhole {
                    node: node.into(),
                    got: s.clone(),
                }),
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| substitute(x, node, vals, errs)),
        Value::Object(m) => m.values_mut().for_each(|x| substitute(x, node, vals, errs)),
        _ => {}
    }
}

/// A `when` with its values put in, or what is wrong with it.
fn decided(w: &Value, node: &str, vals: &BTreeMap<String, Value>) -> Result<bool, Vec<ParamError>> {
    let (mut w, mut errs) = (w.clone(), vec![]);
    substitute(&mut w, node, vals, &mut errs);
    match errs.is_empty() {
        true => eval_when(&w, node).map_err(|e| vec![e]),
        false => Err(errs),
    }
}

/// The first of them, which is what a run says.
fn first(mut errs: Vec<ParamError>) -> ParamError {
    errs.swap_remove(0)
}

/// `when`: a boolean; a list (all must hold); `{eq: [a, b]}` (two substituted values are equal) or `{ne: [a, b]}` (they differ).
fn eval_when(w: &Value, node: &str) -> Result<bool, ParamError> {
    let bad = || ParamError::BadWhen {
        node: node.into(),
        got: show(w),
    };
    match w {
        Value::Bool(b) => Ok(*b),
        Value::Array(a) => a
            .iter()
            .try_fold(true, |acc, x| Ok(acc && eval_when(x, node)?)),
        Value::Object(m) if m.len() == 1 => {
            let (op, p) = m.iter().next().unwrap();
            match (op.as_str(), p.as_array()) {
                ("eq", Some(p)) if p.len() == 2 => Ok(p[0] == p[1]),
                ("ne", Some(p)) if p.len() == 2 => Ok(p[0] != p[1]),
                ("any", Some(p)) => p
                    .iter()
                    .try_fold(false, |acc, x| Ok(acc || eval_when(x, node)?)),
                _ => Err(bad()),
            }
        }
        _ => Err(bad()),
    }
}

/// Whether a `when` holds for these parameter values (`Recipe::values`), as `Recipe::resolve` decides it.
fn holds(
    when: &Option<Value>,
    owner: &str,
    vals: &BTreeMap<String, Value>,
) -> Result<bool, ParamError> {
    let Some(w) = when else {
        return Ok(true);
    };
    decided(w, owner, vals).map_err(first)
}

impl Node {
    /// Whether the step is part of a run with these values (`Recipe::values`). It looks at this step alone: `resolve` can still refuse the values, for example
    /// because a step that is on reads one that is off. A page that shows a choice of values calls `resolve` too, for its error.
    pub fn active(&self, values: &BTreeMap<String, Value>) -> Result<bool, ParamError> {
        holds(&self.when, &self.id, values)
    }
}

impl crate::recipe::ServiceModel {
    /// Whether the service runs this model with these values (`Recipe::values`).
    pub fn active(&self, values: &BTreeMap<String, Value>) -> Result<bool, ParamError> {
        holds(
            &self.when,
            self.model.as_deref().unwrap_or("service_models"),
            values,
        )
    }
}

impl ParamDecl {
    /// Whether the parameter counts in a run with these values (`Recipe::values`). As with `Node::active`, `resolve` can still refuse the values.
    pub fn active(&self, values: &BTreeMap<String, Value>) -> Result<bool, ParamError> {
        holds(&self.when, &self.name, values)
    }

    /// What is wrong with its `when`, given the defaults of all the recipe's parameters.
    pub(crate) fn when_problem(&self, defaults: &BTreeMap<String, Value>) -> Option<String> {
        let own = format!("${{params.{}}}", self.name);
        if self.when.as_ref()?.to_string().contains(&own) {
            return Some("it names the parameter itself".into());
        }
        when_problem(&self.when, defaults)
    }
}

/// What is wrong with a `when` that no run reads, given the defaults of all the recipe's parameters.
pub(crate) fn when_problem(
    when: &Option<Value>,
    defaults: &BTreeMap<String, Value>,
) -> Option<String> {
    let mut w = when.clone()?;
    let mut errs = vec![];
    substitute(&mut w, "", defaults, &mut errs);
    match errs.first() {
        Some(ParamError::Undeclared { name, .. }) => {
            return Some(format!(
                "it uses `{name}`, which the recipe does not declare"
            ));
        }
        Some(_) => return Some("`${params.<name>}` must be the whole value".into()),
        None => {}
    }
    // `eval_when` stops at the first part that decides, so each part is asked by itself
    fn sound(w: &Value) -> bool {
        match (w, w.get("any").and_then(Value::as_array)) {
            (Value::Array(a), _) => a.iter().all(sound),
            (Value::Object(m), Some(any)) if m.len() == 1 => any.iter().all(sound),
            _ => eval_when(w, "").is_ok(),
        }
    }
    (!sound(&w))
        .then(|| "it must be a boolean parameter, `eq`, `ne` or `any`, or a list of these".into())
}

/// The value one run gives a parameter, or its default. A default is checked in either case.
fn value_of(d: &ParamDecl, given: Option<&Value>) -> Result<Value, ParamError> {
    let bad = |why: String| ParamError::BadDecl {
        name: d.name.clone(),
        why,
    };
    if d.values_from.is_some() && (d.ty != ParamType::Enum || d.values.is_some()) {
        return Err(bad(
            "`values_from` is for an enum that writes no `values`".into()
        ));
    }
    if d.ty == ParamType::Enum
        && d.values_from.is_none()
        && d.values.as_ref().is_none_or(Vec::is_empty)
    {
        return Err(bad("an enum needs `values`".into()));
    }
    // a json default is null (nothing given; its schema is still compiled) or an object
    if d.ty == ParamType::Json && !(d.default.is_null() || d.default.is_object()) {
        return Err(bad("a json default must be null or an object".into()));
    }
    let default = if d.ty == ParamType::Json && d.default.is_null() {
        compile(d).map(|_| Value::Null)
    } else {
        check_value(d, &d.default)
    }
    .map_err(|e| bad(format!("its default is invalid: {e}")))?;
    given.map_or(Ok(default), |v| check_value(d, v))
}

impl Recipe {
    /// The parameters that nobody has chosen a model for, among those that a step needs: for each entry of `models:` that a step names and
    /// whose model, version or source still says `${params.<name>}` because its value is `null`. A host asks it of the recipe it is
    /// about to run, resolved or composed, and refuses the run with `ParamError::NotChosen`; a mistake is an `Err` of `resolve` instead.
    pub fn not_chosen(&self) -> Vec<String> {
        let waiting = |v: &str| {
            let names = v.strip_prefix("${params.")?.strip_suffix('}')?;
            Some(names.split(',').map(str::to_owned).collect::<Vec<_>>())
        };
        let mut out: Vec<String> = vec![];
        for (key, m) in &self.models {
            if !self.nodes.iter().any(|n| n.model.as_deref() == Some(key)) {
                continue;
            }
            let all = [
                Some(m.model.as_str()),
                m.version.as_deref(),
                m.source.as_deref(),
            ];
            for name in all.into_iter().flatten().filter_map(waiting).flatten() {
                if !out.contains(&name) {
                    out.push(name);
                }
            }
        }
        out
    }

    /// The declared parameters, for a host that lists them and validates a request against them.
    pub fn params(&self) -> &[ParamDecl] {
        &self.params
    }

    /// The value of every parameter in one run: the given ones, checked against their declarations, and the defaults of the others.
    pub fn values(&self, run: &RunParams) -> Result<BTreeMap<String, Value>, ParamError> {
        let (vals, errs) = self.all_values(run);
        match errs.is_empty() {
            true => Ok(vals),
            false => Err(first(errs)),
        }
    }

    /// The same with all that is wrong; a parameter whose value can't be taken has its default as it is written.
    fn all_values(&self, run: &RunParams) -> (BTreeMap<String, Value>, Vec<ParamError>) {
        let unknown = |n: &&String| !self.params.iter().any(|d| d.name == **n);
        let unknown = run.0.keys().filter(unknown).cloned();
        let mut errs: Vec<ParamError> = unknown.map(ParamError::Unknown).collect();
        let mut vals = BTreeMap::new();
        for d in &self.params {
            let v = value_of(d, run.0.get(&d.name)).unwrap_or_else(|e| {
                errs.push(e);
                d.default.clone()
            });
            vals.insert(d.name.clone(), v);
        }
        (vals, errs)
    }

    /// The recipe for one run: every value checked against its declaration (unknown name, wrong type, out of range, a bad default), defaults filled in,
    /// `${params.<name>}` replaced by the typed value in each node's `params`, and nodes whose `when` is false removed. A removed node's outputs are
    /// taken from its input of the same name (a node `b` off: what read `b.alto` reads the `alto` that fed `b`).
    pub fn resolve(&self, run: &RunParams) -> Result<Recipe, ParamError> {
        self.resolve_all(run).map_err(first)
    }

    /// As `resolve`, with everything that is wrong and not only the first, for whoever writes the recipe. A node whose `when` can't be decided counts as on.
    pub fn resolve_all(&self, run: &RunParams) -> Result<Recipe, Vec<ParamError>> {
        let (vals, mut errs) = self.all_values(run);
        let mut r = self.clone();
        let mut off: Vec<Node> = vec![];
        let mut kept = vec![];
        for mut n in std::mem::take(&mut r.nodes) {
            substitute(&mut n.params, &n.id, &vals, &mut errs);
            for (k, mut w) in std::mem::take(&mut n.headers_when) {
                let known = errs.len();
                // the condition and what it sends alike
                substitute(&mut w, &n.id, &vals, &mut errs);
                if errs.len() > known {
                    continue;
                }
                // `{if: <when>, then: "<value>"}` sends the value only when the condition holds; a bare condition sends `true` or `false`
                let then = w.get("then").and_then(Value::as_str).map(String::from);
                let v = match (w.as_object().map(|m| m.len()), w.get("if"), then) {
                    (Some(2), Some(c), Some(then)) => {
                        eval_when(c, &n.id).map(|on| on.then_some(then))
                    }
                    _ => eval_when(&w, &n.id).map(|on| Some(on.to_string())),
                };
                let v = v.unwrap_or_else(|e| {
                    errs.push(e);
                    None
                });
                let Some(v) = v else { continue };
                if n.headers.insert(k.clone(), v).is_some() {
                    errs.push(ParamError::HeaderTwice {
                        node: n.id.clone(),
                        header: k,
                    });
                }
            }
            if let Some(w) = n.when.as_mut() {
                let known = errs.len();
                substitute(w, &n.id, &vals, &mut errs);
                if errs.len() == known {
                    match eval_when(w, &n.id) {
                        Ok(true) => {}
                        Ok(false) => {
                            off.push(n);
                            continue;
                        }
                        Err(e) => errs.push(e),
                    }
                }
            }
            kept.push(n);
        }
        r.nodes = kept;
        // a model that a recipe asks for may follow a parameter: its name, its version and where it comes from
        for (key, req) in &mut r.models {
            let at = format!("models.{key}");
            let mut one = |v: &mut String| {
                let mut x = Value::String(v.clone());
                substitute(&mut x, &at, &vals, &mut errs);
                match x {
                    // nobody has chosen: the placeholder stays, and says which parameter is waiting
                    Value::Null => {}
                    Value::String(s) => *v = s,
                    Value::Number(n) => *v = n.to_string(),
                    x => errs.push(ParamError::WrongType {
                        name: at.clone(),
                        want: "text",
                        got: show(&x),
                    }),
                }
            };
            one(&mut req.model);
            req.version.iter_mut().for_each(&mut one);
            req.source.iter_mut().for_each(&mut one);
        }
        // a switched-off node's output reads what its same-named input reads; chains of switched-off nodes follow through
        // an output with no same-named input (a node that only produces) is an error only if something still reads it
        let mut via: BTreeMap<String, String> = BTreeMap::new();
        let mut dead: BTreeMap<String, (String, String)> = BTreeMap::new();
        for n in &off {
            for port in n.outputs.keys() {
                let wire = format!("{}.{port}", n.id);
                match n.inputs.get(port) {
                    Some(from) => {
                        via.insert(wire, from.from.clone());
                    }
                    None => {
                        dead.insert(wire, (n.id.clone(), port.clone()));
                    }
                }
            }
        }
        let follow = |mut w: String| {
            // bounded, so a (checked-elsewhere) cycle cannot loop
            for _ in 0..via.len() + 1 {
                match via.get(&w) {
                    Some(next) => w = next.clone(),
                    None => break,
                }
            }
            w
        };
        for m in &mut r.nodes {
            for w in m.inputs.values_mut() {
                w.from = follow(w.from.clone());
            }
        }
        for w in r.outputs.iter_mut().filter_map(|o| o.wire.as_mut()) {
            w.from = follow(w.from.clone());
        }
        let read = r
            .nodes
            .iter()
            .flat_map(|m| m.inputs.values())
            .chain(r.outputs.iter().filter_map(|o| o.wire.as_ref()));
        for w in read {
            if let Some((node, port)) = dead.get(&w.from) {
                let e = ParamError::NoBypass {
                    node: node.clone(),
                    port: port.clone(),
                };
                if !errs.contains(&e) {
                    errs.push(e);
                }
            }
        }
        if !errs.is_empty() {
            return Err(errs);
        }
        Ok(r)
    }
}
