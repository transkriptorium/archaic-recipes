//! One call, bytes in and bytes out: the same path in the host's process and in a service, so that moving a function changes no output.
use crate::GlueError;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

/// The params' schema, compiled at the first call.
pub struct ParamsCheck {
    schema: &'static str,
    compiled: OnceLock<Result<jsonschema::Validator, String>>,
}

fn bad_params(field: &str, message: impl ToString) -> GlueError {
    let field = if field.is_empty() { "/" } else { field };
    GlueError::Params {
        field: field.into(),
        message: message.to_string(),
    }
}

fn compile(schema: &str) -> Result<jsonschema::Validator, String> {
    let schema: Value = serde_json::from_str(schema).map_err(|e| e.to_string())?;
    jsonschema::validator_for(&schema).map_err(|e| e.to_string())
}

impl ParamsCheck {
    pub const fn new(schema: &'static str) -> Self {
        Self {
            schema,
            compiled: OnceLock::new(),
        }
    }

    /// The first thing that is wrong with the params.
    fn check(&self, params: &Value) -> Result<(), GlueError> {
        let compiled = self.compiled.get_or_init(|| compile(self.schema));
        let v = compiled.as_ref().map_err(|e| bad_params("(schema)", e))?;
        match v.iter_errors(params).next() {
            Some(e) => Err(bad_params(&e.instance_path.to_string(), &e)),
            None => Ok(()),
        }
    }
}

/// `a.b[0].c` as serde_path_to_error counts it, as a JSON pointer.
fn pointer(path: &serde_path_to_error::Path) -> String {
    use serde_path_to_error::Segment as S;
    let one = |s: &S| match s {
        S::Seq { index } => format!("/{index}"),
        S::Map { key } => format!("/{}", key.replace('~', "~0").replace('/', "~1")),
        S::Enum { variant } => format!("/{variant}"),
        S::Unknown => "/?".into(),
    };
    let p: String = path.iter().map(one).collect();
    if p.is_empty() { "/".into() } else { p }
}

fn parse<T: DeserializeOwned>(json: &[u8]) -> Result<T, (String, String)> {
    let mut de = serde_json::Deserializer::from_slice(json);
    let v = serde_path_to_error::deserialize(&mut de)
        .map_err(|e| (pointer(e.path()), e.into_inner().to_string()))?;
    de.end().map_err(|e| ("/".into(), e.to_string()))?;
    Ok(v)
}

pub fn call<I: DeserializeOwned, P: DeserializeOwned, O: Serialize>(
    check: &ParamsCheck,
    inputs: &[u8],
    params: &[u8],
    f: impl FnOnce(I, &P) -> Result<O, GlueError>,
) -> Result<Vec<u8>, GlueError> {
    let params = if params.is_empty() { b"{}" } else { params };
    let params: Value = serde_json::from_slice(params).map_err(|e| bad_params("/", e))?;
    check.check(&params)?;
    let params = params.to_string();
    let params: P = parse(params.as_bytes()).map_err(|(at, e)| bad_params(&at, e))?;
    let inputs = parse(inputs).map_err(|(field, message)| GlueError::Input { field, message })?;
    // the same answer in both tiers, instead of a broken page here and a broken connection there
    let out = catch_unwind(AssertUnwindSafe(|| f(inputs, &params))).unwrap_or_else(|p| {
        let text = p.downcast_ref::<&str>().map(|s| s.to_string());
        let text = text.or_else(|| p.downcast_ref::<String>().cloned());
        let text = text.unwrap_or_else(|| "without a text".into());
        Err(GlueError::failed(format!("the function panicked: {text}")))
    })?;
    serde_json::to_vec(&out).map_err(|e| GlueError::failed(format!("its output: {e}")))
}
