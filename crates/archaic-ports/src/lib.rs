//! The types a glue function takes and gives: a page's lines, regions and tables as plain data, images and documents as links. They know no library of page
//! documents; the host turns its own pages into these and back. Changes only add: a new field is an `Option` or has a default, and what would break a
//! function that exists gets a new name.
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};

/// A type that may stand at a port of a glue function. `KIND` is the type of the port as a recipe names it.
///
/// ```compile_fail,E0277
/// fn port<T: archaic_ports::Port>() {}
/// port::<String>();
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a port of a glue function",
    label = "not one of the types of `archaic_ports`",
    note = "a port is one of the types of `archaic_ports`, a `Vec` of them or a `serde_json::Value`"
)]
pub trait Port: Serialize + DeserializeOwned + JsonSchema {
    const KIND: &'static str = "json";
}

impl Port for Lines {
    const KIND: &'static str = "pool";
}
impl Port for ImageRef {
    const KIND: &'static str = "image";
}
impl Port for Regions {}
impl Port for PageRef {}
impl Port for Table {}
impl Port for AltoRef {}
impl Port for Inline {}
impl Port for serde_json::Value {}
impl<T: Port> Port for Vec<T> {}

/// The lines of a page, in the page's order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Lines {
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Line {
    pub id: String,
    /// The engine this line fell back to.
    #[serde(default)]
    pub source: Option<String>,
    pub words: Vec<Word>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Word {
    /// The first is the word as the page has it, the others are its alternatives.
    pub readings: Vec<Reading>,
    /// The text of the first reading may not change.
    #[serde(default)]
    pub locked: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Reading {
    /// Where the host has this reading: keep it, so that it can be written back.
    pub slot: u32,
    pub text: String,
    /// The engine that read it.
    #[serde(default)]
    pub source: Option<String>,
    /// How sure the engine is, 0 to 1.
    #[serde(serialize_with = "finite")]
    pub wc: f64,
}

/// JSON has no NaN and no infinity: serde_json writes them as `null`.
fn finite<S: Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
    if !v.is_finite() {
        return Err(serde::ser::Error::custom(format!(
            "wc is {v}, not a number"
        )));
    }
    s.serialize_f64(*v)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Regions {
    pub regions: Vec<Region>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Region {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub class: Option<String>,
    /// Corners in pixels of the page's image.
    pub polygon: Vec<[i64; 2]>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PageRef {
    pub page_id: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub image: Option<ImageRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Table {
    pub id: String,
    pub rows: u32,
    pub cols: u32,
    pub cells: Vec<Cell>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Cell {
    pub row: u32,
    pub col: u32,
    pub row_span: u32,
    pub col_span: u32,
    pub line_ids: Vec<String>,
}

/// A link as it comes, not yet looked at.
#[derive(Deserialize, JsonSchema)]
struct Link {
    #[schemars(regex(pattern = "^https://."))]
    uri: String,
    #[serde(default)]
    sha256: Option<String>,
}

macro_rules! link {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(try_from = "Link")]
        pub struct $name {
            pub uri: String,
            pub sha256: Option<String>,
        }

        impl TryFrom<Link> for $name {
            type Error = &'static str;
            fn try_from(l: Link) -> Result<Self, Self::Error> {
                match l.uri.strip_prefix("https://") {
                    Some(rest) if !rest.is_empty() => Ok(Self { uri: l.uri, sha256: l.sha256 }),
                    _ => Err("a link must start with https://"),
                }
            }
        }
    };
}

link!(
    /// An image, always as a link and never as bytes.
    ImageRef
);
link!(
    /// An ALTO document, always as a link.
    AltoRef
);

/// The most bytes that travel inside a call.
pub const INLINE_MAX: usize = 64 * 1024;
const TOO_LONG: &str = "inline bytes over 65536: send it by uri";

/// A few bytes, as base64 in the JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
pub struct Inline(Vec<u8>);

impl Inline {
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl TryFrom<Vec<u8>> for Inline {
    type Error = String;
    fn try_from(b: Vec<u8>) -> Result<Self, String> {
        if b.len() > INLINE_MAX {
            return Err(TOO_LONG.into());
        }
        Ok(Self(b))
    }
}

impl TryFrom<String> for Inline {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        if s.len() > INLINE_MAX.div_ceil(3) * 4 {
            return Err(TOO_LONG.into());
        }
        let b = STANDARD.decode(s).map_err(|e| format!("base64: {e}"))?;
        b.try_into()
    }
}

impl From<Inline> for String {
    fn from(b: Inline) -> String {
        STANDARD.encode(b.0)
    }
}
