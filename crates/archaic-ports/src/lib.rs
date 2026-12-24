//! The types a glue function takes and gives: a page's lines, regions and tables as plain data, images as links. They know no library of page
//! documents; the host turns its own pages into these and back.
//!
//! They can grow without breaking a function that exists. A new field is an `Option` or has a default. A type is made with `new` and not field by field.
//! And what a function
//! does not know of a page it still gives back, if it changes the values it got: every type keeps the fields it has no name for in `rest`. A value made with
//! `new` has only what is put into it, so a new `Line` in the place of an old one loses what the old one had.
//!
//! Floats travel with all their digits. serde_json reads them exactly only with its feature `float_roundtrip`: this crate switches it on for the whole
//! program it is linked into, and a program on the other side that reads these types with serde_json and without this crate must do it itself. Python's
//! `json` is exact.
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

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
    /// An input of this type may be left out.
    const OPTIONAL: bool = false;

    /// Puts all it holds that can be nested without end into `out`. To throw such a value away as it is takes a call for each level, and some ten thousand of them end
    /// the program.
    #[doc(hidden)]
    fn take_apart(self, _: &mut Vec<Value>)
    where
        Self: Sized,
    {
    }
}

fn apart(rest: Rest, out: &mut Vec<Value>) {
    out.extend(rest.into_iter().map(|(_, v)| v));
}

// Every field by its name and no `..`: whoever adds one to a type has to say here whether it can hold something that is nested without end.
impl Port for Lines {
    const KIND: &'static str = "pool";
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self { lines, rest } = self;
        lines.into_iter().for_each(|l| l.take_apart(out));
        apart(rest, out);
    }
}
impl Port for ImageRef {
    const KIND: &'static str = "image";
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self {
            uri: _,
            sha256: _,
            bytes: _,
            rest,
        } = self;
        apart(rest, out);
    }
}
impl Port for Regions {
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self { regions, rest } = self;
        regions.into_iter().for_each(|r| r.take_apart(out));
        apart(rest, out);
    }
}
impl Port for PageRef {
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self {
            page_id: _,
            width: _,
            height: _,
            image,
            rest,
        } = self;
        image.take_apart(out);
        apart(rest, out);
    }
}
impl Port for Table {
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self {
            id: _,
            rows: _,
            cols: _,
            cells,
            rest,
        } = self;
        cells.into_iter().for_each(|c| c.take_apart(out));
        apart(rest, out);
    }
}
impl Line {
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self {
            id: _,
            source: _,
            words,
            rest,
        } = self;
        words.into_iter().for_each(|w| w.take_apart(out));
        apart(rest, out);
    }
}
impl Word {
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self {
            readings,
            locked: _,
            rest,
        } = self;
        readings.into_iter().for_each(|r| r.take_apart(out));
        apart(rest, out);
    }
}
impl Reading {
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self {
            slot: _,
            text: _,
            source: _,
            wc: _,
            rest,
        } = self;
        apart(rest, out);
    }
}
impl Region {
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self {
            id: _,
            kind: _,
            class: _,
            polygon: _,
            rest,
        } = self;
        apart(rest, out);
    }
}
impl Cell {
    fn take_apart(self, out: &mut Vec<Value>) {
        let Self {
            row: _,
            col: _,
            row_span: _,
            col_span: _,
            line_ids: _,
            rest,
        } = self;
        apart(rest, out);
    }
}
impl Port for Inline {}
impl Port for Value {
    fn take_apart(self, out: &mut Vec<Value>) {
        out.push(self);
    }
}
impl<T: Port> Port for Vec<T> {
    fn take_apart(self, out: &mut Vec<Value>) {
        self.into_iter().for_each(|v| v.take_apart(out));
    }
}
/// An input that need not be there.
impl<T: Port> Port for Option<T> {
    const KIND: &'static str = T::KIND;
    const OPTIONAL: bool = true;
    fn take_apart(self, out: &mut Vec<Value>) {
        self.into_iter().for_each(|v| v.take_apart(out));
    }
}

/// The fields of a newer version of a type.
pub type Rest = Map<String, Value>;

/// Writes `rest`, unless it holds a field that the type has itself: which of the two would count depends on who reads it.
mod rest {
    use super::Rest;
    use serde::ser::{Error, Serialize, Serializer};

    macro_rules! rest_of {
        ($($name:ident: $($field:literal)*,)*) => { $(
            pub fn $name<S: Serializer>(r: &Rest, s: S) -> Result<S::Ok, S::Error> {
                match r.keys().find(|k| [$($field),*].contains(&k.as_str())) {
                    Some(k) => Err(S::Error::custom(format!("`rest` holds `{k}`, which is a field of its own"))),
                    None => r.serialize(s),
                }
            }
        )* };
    }
    rest_of! {
        lines: "lines",
        line: "id" "source" "words",
        word: "readings" "locked",
        reading: "slot" "text" "source" "wc",
        regions: "regions",
        region: "id" "kind" "class" "polygon",
        page_ref: "page_id" "width" "height" "image",
        table: "id" "rows" "cols" "cells",
        cell: "row" "col" "row_span" "col_span" "line_ids",
        link: "uri" "sha256" "bytes",
    }
}

/// The lines of a page, in the page's order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct Lines {
    pub lines: Vec<Line>,
    /// What this version has no name for.
    #[serde(flatten, serialize_with = "rest::lines")]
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
    #[serde(flatten, serialize_with = "rest::line")]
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
    #[serde(flatten, serialize_with = "rest::word")]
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
    #[serde(flatten, serialize_with = "rest::reading")]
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
    #[serde(flatten, serialize_with = "rest::regions")]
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
    #[serde(flatten, serialize_with = "rest::region")]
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
    #[serde(flatten, serialize_with = "rest::page_ref")]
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
    #[serde(flatten, serialize_with = "rest::table")]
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
    #[serde(flatten, serialize_with = "rest::cell")]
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

/// An image. In JSON it is a link, going in and coming out, and never bytes. The images of a call's own inputs come beside it, as the function has no
/// network, and `bytes` gives them.
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Link")]
#[non_exhaustive]
pub struct ImageRef {
    pub uri: String,
    pub sha256: Option<String>,
    #[serde(skip)]
    bytes: Option<Arc<[u8]>>,
    #[serde(flatten, serialize_with = "rest::link")]
    pub rest: Rest,
}

/// What a host hands over, by link.
pub type Fetched = BTreeMap<String, Arc<[u8]>>;

thread_local!(static FETCHED: RefCell<Fetched> = const { RefCell::new(Fetched::new()) });

/// For a host: every `ImageRef` that `f` reads from JSON on this thread has its bytes from `images`, if they are there.
pub fn with_images<T>(images: Fetched, f: impl FnOnce() -> T) -> T {
    struct Back(Fetched);
    impl Drop for Back {
        fn drop(&mut self) {
            FETCHED.set(std::mem::take(&mut self.0));
        }
    }
    let _back = Back(FETCHED.replace(images));
    f()
}

impl std::fmt::Debug for ImageRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.bytes.as_ref().map(|b| b.len());
        write!(f, "ImageRef({}, bytes: {n:?})", self.uri)
    }
}

impl ImageRef {
    pub fn new(uri: impl Into<String>) -> Result<Self, &'static str> {
        let (uri, sha256, rest) = (uri.into(), None, Rest::new());
        Link { uri, sha256, rest }.try_into()
    }

    /// The file as it is stored, JPEG or PNG for example. Only an image that is an input of its own comes with the call: one inside another value is not.
    pub fn bytes(&self) -> Result<&[u8], &'static str> {
        let b = self.bytes.as_deref();
        b.ok_or("this image did not come with the call: only an input that is an image does")
    }
}

impl TryFrom<Link> for ImageRef {
    type Error = &'static str;
    fn try_from(l: Link) -> Result<Self, Self::Error> {
        if l.uri.strip_prefix("https://").is_none_or(str::is_empty) {
            return Err("a link must start with https://");
        }
        if l.rest.contains_key("bytes") {
            return Err("an image is sent as a link, without `bytes`");
        }
        let bytes = FETCHED.with_borrow(|f| f.get(&l.uri).cloned());
        Ok(Self {
            uri: l.uri,
            sha256: l.sha256,
            bytes,
            rest: l.rest,
        })
    }
}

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
