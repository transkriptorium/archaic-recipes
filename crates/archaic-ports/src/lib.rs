//! The types a glue function takes and gives: a page's lines, regions and tables as plain data, images and documents as links. They know no library of page
//! documents; the host turns its own pages into these and back.
//!
//! They can grow without breaking a function that exists. A new field is an `Option` or has a default. A type is made with `new` and not field by field.
//! And what a function does not know of a page it still gives back: every type keeps the fields it has no name for in `rest`.
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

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
impl Port for Value {}
impl<T: Port> Port for Vec<T> {}
/// An input that need not be there.
impl<T: Port> Port for Option<T> {
    const KIND: &'static str = T::KIND;
}

/// The fields of a newer version of a type.
pub type Rest = Map<String, Value>;

/// The lines of a page, in the page's order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct Lines {
    pub lines: Vec<Line>,
    /// What this version has no name for.
    #[serde(flatten)]
    pub rest: Rest,
}

impl Lines {
    pub fn new(lines: Vec<Line>) -> Self {
        Self {
            lines,
            rest: Rest::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct Line {
    pub id: String,
    /// The engine this line fell back to.
    #[serde(default)]
    pub source: Option<String>,
    pub words: Vec<Word>,
    /// What this version has no name for.
    #[serde(flatten)]
    pub rest: Rest,
}

impl Line {
    pub fn new(id: impl Into<String>, words: Vec<Word>) -> Self {
        Self {
            id: id.into(),
            words,
            source: None,
            rest: Rest::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct Word {
    /// The first is the word as the page has it, the others are its alternatives.
    pub readings: Vec<Reading>,
    /// The text of the first reading may not change.
    #[serde(default)]
    pub locked: bool,
    /// What this version has no name for.
    #[serde(flatten)]
    pub rest: Rest,
}

impl Word {
    pub fn new(readings: Vec<Reading>) -> Self {
        Self {
            readings,
            locked: false,
            rest: Rest::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct Reading {
    /// Where the host has this reading: keep it, so that it can be written back.
    pub slot: u32,
    pub text: String,
    /// The engine that read it.
    #[serde(default)]
    pub source: Option<String>,
    /// How sure the engine is, 0 to 1.
    #[serde(serialize_with = "sure", deserialize_with = "is_sure")]
    #[schemars(range(min = 0, max = 1))]
    pub wc: f64,
    /// What this version has no name for.
    #[serde(flatten)]
    pub rest: Rest,
}

impl Reading {
    pub fn new(slot: u32, text: impl Into<String>, wc: f64) -> Self {
        Self {
            slot,
            text: text.into(),
            wc,
            source: None,
            rest: Rest::new(),
        }
    }
}

/// Between 0 and 1; JSON would write NaN as `null`.
fn check(v: f64) -> Result<f64, String> {
    match (0.0..=1.0).contains(&v) {
        true => Ok(v),
        false => Err(format!("wc is {v}, and must be from 0 to 1")),
    }
}

fn sure<S: Serializer>(v: &f64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(check(*v).map_err(serde::ser::Error::custom)?)
}

fn is_sure<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    check(f64::deserialize(d)?).map_err(serde::de::Error::custom)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct Regions {
    pub regions: Vec<Region>,
    /// What this version has no name for.
    #[serde(flatten)]
    pub rest: Rest,
}

impl Regions {
    pub fn new(regions: Vec<Region>) -> Self {
        Self {
            regions,
            rest: Rest::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct Region {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub class: Option<String>,
    /// Corners in pixels of the page's image.
    pub polygon: Vec<[i64; 2]>,
    /// What this version has no name for.
    #[serde(flatten)]
    pub rest: Rest,
}

impl Region {
    pub fn new(id: impl Into<String>, kind: impl Into<String>, polygon: Vec<[i64; 2]>) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            polygon,
            class: None,
            rest: Rest::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct PageRef {
    pub page_id: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub image: Option<ImageRef>,
    /// What this version has no name for.
    #[serde(flatten)]
    pub rest: Rest,
}

impl PageRef {
    pub fn new(page_id: impl Into<String>, width: u32, height: u32) -> Self {
        Self {
            page_id: page_id.into(),
            width,
            height,
            image: None,
            rest: Rest::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct Table {
    pub id: String,
    pub rows: u32,
    pub cols: u32,
    pub cells: Vec<Cell>,
    /// What this version has no name for.
    #[serde(flatten)]
    pub rest: Rest,
}

impl Table {
    pub fn new(id: impl Into<String>, rows: u32, cols: u32, cells: Vec<Cell>) -> Self {
        Self {
            id: id.into(),
            rows,
            cols,
            cells,
            rest: Rest::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct Cell {
    pub row: u32,
    pub col: u32,
    pub row_span: u32,
    pub col_span: u32,
    pub line_ids: Vec<String>,
    /// What this version has no name for.
    #[serde(flatten)]
    pub rest: Rest,
}

impl Cell {
    pub fn new(row: u32, col: u32, line_ids: Vec<String>) -> Self {
        Self {
            row,
            col,
            line_ids,
            row_span: 1,
            col_span: 1,
            rest: Rest::new(),
        }
    }
}

/// A link as it comes, not yet looked at.
#[derive(Deserialize, JsonSchema)]
struct Link {
    #[schemars(regex(pattern = "^https://."))]
    uri: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(flatten)]
    rest: Rest,
}

macro_rules! link {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(try_from = "Link")]
        #[non_exhaustive]
        pub struct $name {
            pub uri: String,
            pub sha256: Option<String>,
            #[serde(flatten)]
            pub rest: Rest,
        }

        impl $name {
            pub fn new(uri: impl Into<String>) -> Result<Self, &'static str> {
                let (uri, sha256, rest) = (uri.into(), None, Rest::new());
                Link { uri, sha256, rest }.try_into()
            }
        }

        impl TryFrom<Link> for $name {
            type Error = &'static str;
            fn try_from(l: Link) -> Result<Self, Self::Error> {
                match l.uri.strip_prefix("https://") {
                    Some(rest) if !rest.is_empty() => Ok(Self { uri: l.uri, sha256: l.sha256, rest: l.rest }),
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
