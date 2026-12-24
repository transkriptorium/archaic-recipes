//! A glue function is one plain Rust function in a crate of its own, used as a step of a recipe:
//!
//! ```ignore
//! archaic_glue::params!(); // the type `Params`, from params.schema.json
//!
//! #[archaic_glue::function(name = "scale", output = "page")]
//! pub fn scale(page: Lines, params: &Params) -> Result<Lines, GlueError> { ... }
//! ```
//!
//! Its inputs are ports by their names, its output the port `output` (`out` without it), its version that of the crate. A param is a number, a whole
//! number, a text, one of some texts, or yes or no; `params.schema.json` says which there are, with their bounds and defaults, and every call is held
//! against it. A param that is neither required nor has a default is an `Option`. The attribute makes the type
//! `ScaleFunction`, by which a program serves it and a host puts it on its list (`Registry`). A host calls it in its own process or as a service; both go through the same bytes.
//!
//! Change the values you were given and give them back: a page holds more than a function knows of it, and that stays in them. A new `Line` has only what you
//! put into it.
//!
//! What can't be seen from here: `json!(f64::NAN)` is `null` from the start.
mod call;
mod error;
#[cfg(feature = "build")]
mod fingerprint;
mod here;
mod json;
mod openapi;
mod params;
mod program;

pub use archaic_glue_macros::{function, params};
pub use error::GlueError;
#[cfg(feature = "build")]
pub use fingerprint::{brought_in, fingerprint};
pub use here::{
    IMAGES_MAX, JSON_MAX, OUTPUT_MAX, PARAMS_MAX, TIME_MAX, TURN_TIME, at_once, call_here,
    call_within, gave_too_much, never_ended, took_too_long,
};
pub use params::Params;
pub use program::{pack, program, sent_with_the_call};

/// Inputs and params in, output or error out, all as JSON.
pub type CallJson = fn(inputs: &[u8], params: &[u8]) -> Result<Vec<u8>, GlueError>;

/// An input port: its name and the type a recipe gives it (`archaic_ports::Port::KIND`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Input {
    pub name: &'static str,
    pub kind: &'static str,
    /// An `Option`: a recipe may leave it unwired.
    pub optional: bool,
}

/// A function and all there is to know of it.
pub struct GlueFn {
    pub name: &'static str,
    pub version: &'static str,
    /// The crate it is in.
    pub krate: &'static str,
    pub inputs: &'static [Input],
    /// Its name and type.
    pub output: (&'static str, &'static str),
    /// `params.schema.json` as it is.
    pub params_schema: &'static str,
    /// Inputs as one JSON object by port, params as JSON (nothing is `{}`); gives one JSON object with the output port.
    pub call_json: CallJson,
    pub openapi: fn() -> serde_json::Value,
}

impl GlueFn {
    /// What a recipe and a catalogue need to know of it.
    pub fn signature(&self) -> serde_json::Value {
        let map = |ports: &mut dyn Iterator<Item = (&str, &str)>| -> serde_json::Value {
            let ports = ports.map(|(p, t)| (p.to_string(), t.into()));
            serde_json::Value::Object(ports.collect())
        };
        let optional = self.inputs.iter().filter(|i| i.optional);
        let optional: Vec<&str> = optional.map(|i| i.name).collect();
        let params: serde_json::Value =
            serde_json::from_str(self.params_schema).unwrap_or_default();
        let mut v = serde_json::json!({
            "name": self.name,
            "version": self.version,
            "inputs": map(&mut self.inputs.iter().map(|i| (i.name, i.kind))),
            "outputs": map(&mut [self.output].into_iter()),
            "params_schema": params,
        });
        if !optional.is_empty() {
            v["optional"] = optional.into();
        }
        v
    }
}

/// The functions a host has in its own program: `Registry::new(&[ReadingVoteFunction::ENTRY, ...])`. A list the compiler checks: a crate that is missing from
/// it, or that was built against another version of this one, does not compile.
pub struct Registry(Vec<&'static GlueFn>);

impl Registry {
    /// An error names two crates with one function, `name@version`, and tells when numbers would not stay in this program as they do in the other tier.
    pub fn new(functions: &[&'static GlueFn]) -> Result<Self, String> {
        json::check_numbers()?;
        let same = |a: &GlueFn, b: &GlueFn| a.name == b.name && a.version == b.version;
        for (n, a) in functions.iter().enumerate() {
            if let Some(b) = functions[n + 1..].iter().find(|b| same(a, b)) {
                return Err(format!(
                    "{}@{} is linked twice, from {} and from {}",
                    a.name, a.version, a.krate, b.krate
                ));
            }
        }
        Ok(Self(functions.into()))
    }

    pub fn all(&self) -> &[&'static GlueFn] {
        &self.0
    }

    pub fn find(&self, name: &str, version: &str) -> Option<&'static GlueFn> {
        let mut all = self.0.iter().copied();
        all.find(|f| f.name == name && f.version == version)
    }
}

/// The type `#[function]` makes for each function.
pub trait Function: 'static {
    const ENTRY: &'static GlueFn;
}

/// For the code the attribute writes. No crate is handed on here, and no macro: a function could use it in its own name.
#[doc(hidden)]
pub mod __private {
    pub use crate::call::{Values, call};
    pub use crate::openapi::{openapi, shape};
    pub use crate::params::{Kind, Rule};
    pub use archaic_ports::Port;
    pub use std::vec::Vec;
}
