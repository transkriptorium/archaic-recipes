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
//! against it. A param that is neither required nor has a default is an `Option`. The attribute registers the function (`find`) and makes the type
//! `ScaleFunction`, by which a program can serve it. A host calls it in its own process or as a service; both go through the same bytes.
//!
//! Change the values you were given and give them back: a page holds more than a function knows of it, and that stays in them. A new `Line` has only what you
//! put into it.
//!
//! What can't be seen from here: `json!(f64::NAN)` is `null` from the start.
mod call;
mod error;
#[cfg(feature = "build")]
mod fingerprint;
mod json;
mod openapi;
mod params;

pub use archaic_glue_macros::{function, params};
pub use error::GlueError;
#[cfg(feature = "build")]
pub use fingerprint::{brought_in, fingerprint};
pub use params::Params;

/// Inputs and params in, output or error out, all as JSON.
pub type CallJson = fn(inputs: &[u8], params: &[u8]) -> Result<Vec<u8>, GlueError>;

/// A registered function. Ports are a name and the type a recipe gives it (`archaic_ports::Port::KIND`).
pub struct GlueFn {
    pub name: &'static str,
    pub version: &'static str,
    /// The crate it is in.
    pub krate: &'static str,
    pub inputs: &'static [(&'static str, &'static str)],
    pub output: (&'static str, &'static str),
    /// `params.schema.json` as it is.
    pub params_schema: &'static str,
    /// Inputs as one JSON object by port, params as JSON (nothing is `{}`); gives one JSON object with the output port.
    pub call_json: CallJson,
    pub openapi: fn() -> serde_json::Value,
}

/// Every function linked into this program. The linker drops a crate that nothing names: the program needs a `use glue_x as _;` for each.
#[linkme::distributed_slice]
pub static REGISTRY: [GlueFn];

pub fn registry() -> &'static [GlueFn] {
    &REGISTRY
}

/// For a host to ask when it starts: whether a function is linked twice under one name and version (the error names both crates), and whether numbers stay
/// as they are in the other tier.
pub fn check_registry() -> Result<(), String> {
    json::check_numbers()?;
    let mut all = registry().iter();
    all.try_for_each(|f| find(f.name, f.version).map(drop))
}

/// The function `name@version`. An error when none is linked, and when two are, which would leave the choice to the linker.
pub fn find(name: &str, version: &str) -> Result<&'static GlueFn, String> {
    let is = |f: &&GlueFn| f.name == name && f.version == version;
    let mut found = registry().iter().filter(is);
    match (found.next(), found.next()) {
        (Some(f), None) => Ok(f),
        (None, _) => Err(format!("no function {name}@{version} is linked")),
        (Some(a), Some(b)) => Err(format!(
            "{name}@{version} is linked twice, from {} and from {}",
            a.krate, b.krate
        )),
    }
}

/// The type `#[function]` makes for each function.
pub trait Function: 'static {
    const ENTRY: &'static GlueFn;
}

/// For the code the attribute writes.
#[doc(hidden)]
pub mod __private {
    pub use crate::call::call;
    pub use crate::openapi::openapi;
    pub use crate::params::{Kind, Rule};
    pub use archaic_ports::Port;
    pub use std::vec::Vec;
    pub use {linkme, schemars, serde};
}
