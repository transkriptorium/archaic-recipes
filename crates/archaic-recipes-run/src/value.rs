use crate::tree::{self, AltoTree};
use archaic_recipes_core::LayoutRegion;
use bytes::Bytes;
use serde_json::Value as Json;
use std::any::Any;
use std::sync::{Arc, Mutex, OnceLock};

/// The declaration lxml writes and every ALTO transform puts before its root.
pub const XML_DECL: &str = "<?xml version='1.0' encoding='UTF-8'?>\n";

/// A page document between nodes; Stage 4 adds the TSDO page.
#[derive(Debug, Clone)]
pub enum Doc {
    Alto(Arc<AltoTree>),
}

/// What flows along a wire; cloning shares the payload.
#[derive(Debug, Clone)]
pub enum Value {
    Image(Arc<Bytes>),
    Layout(Arc<Vec<LayoutRegion>>),
    PeroResult(Arc<Json>),
    /// An ALTO string, until every transform reads and writes `Doc`.
    Alto(Arc<AltoText>),
    Doc(Arc<Doc>),
    Json(Arc<Json>),
    Text(Arc<String>),
    /// A page as a pool of lines; it has no JSON or ALTO form.
    Pool(Arc<dyn crate::pool::AnyPool>),
    /// A page document of the host's own type; it has no ALTO form.
    Tsdo(Arc<TsdoDoc>),
    /// One whole file of the page: bytes with an extension from `FILE_TYPES`.
    File(Arc<FileData>),
}

/// The extensions a file output may have, with the media type of each. The only way to a name on disk or in a bucket from a step's data is through this list.
/// `html`, `xml` and `zip` are in it: what a step makes of a page can hold text that a model or a printed page said, so a program that serves such a file to a
/// browser must send it as an attachment, never to be shown.
pub const FILE_TYPES: [(&str, &str); 10] = [
    ("pdf", "application/pdf"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("csv", "text/csv"),
    ("tsv", "text/tab-separated-values"),
    ("txt", "text/plain"),
    ("json", "application/json"),
    ("xml", "application/xml"),
    ("html", "text/html"),
    ("zip", "application/zip"),
];

/// The most a file of one page may have: a step that makes more fails its page.
pub const MAX_FILE_BYTES: usize = 256 << 20;

/// A file of one page: its bytes, and an extension that is one of `FILE_TYPES`, so that the media type is known and no name comes from the data.
#[derive(Debug)]
pub struct FileData {
    ext: &'static str,
    media_type: &'static str,
    bytes: Bytes,
}

impl FileData {
    /// An error says what is wrong: an extension that is not in the list (any capitals are lowered), no bytes, or more than `MAX_FILE_BYTES`.
    pub fn new(ext: &str, bytes: Bytes) -> Result<Self, String> {
        let ext = ext.to_ascii_lowercase();
        let (ext, media_type) = FILE_TYPES.iter().find(|(e, _)| *e == ext).ok_or_else(|| {
            let all: Vec<_> = FILE_TYPES.iter().map(|(e, _)| *e).collect();
            format!(
                "a file cannot have the extension `{ext}`; the allowed ones are {}",
                all.join(", ")
            )
        })?;
        if bytes.is_empty() {
            return Err("a file has no bytes".into());
        }
        if bytes.len() > MAX_FILE_BYTES {
            return Err(format!(
                "a file of {} bytes is over the limit of {MAX_FILE_BYTES}",
                bytes.len()
            ));
        }
        Ok(FileData {
            ext,
            media_type,
            bytes,
        })
    }

    pub fn ext(&self) -> &'static str {
        self.ext
    }

    pub fn media_type(&self) -> &'static str {
        self.media_type
    }

    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }
}

/// A host's page document; its transforms take it back with `as_any`.
pub trait AnyTsdo: Any + Send + Sync {
    fn to_json(&self) -> Result<Vec<u8>, String>;
    fn as_any(&self) -> &dyn Any;
}

/// A page document as a file, a parsed page, or both. The engine cannot parse it: the host's reader comes with the first use.
pub struct TsdoDoc {
    name: String,
    file: Bytes,
    page: OnceLock<Arc<dyn AnyTsdo>>,
    /// Held while the file is parsed, so it is parsed once and its memory used once.
    reading: Mutex<()>,
}

impl std::fmt::Debug for TsdoDoc {
    // a page is long; its name and size are what a reader wants
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TsdoDoc")
            .field("name", &self.name)
            .field("file_len", &self.file.len())
            .finish_non_exhaustive()
    }
}

impl TsdoDoc {
    /// `name` is the file's name; its suffix tells the reader the format.
    pub fn from_file(name: String, bytes: Bytes) -> Self {
        TsdoDoc {
            name,
            file: bytes,
            page: OnceLock::new(),
            reading: Mutex::new(()),
        }
    }

    pub fn from_page(page: Arc<dyn AnyTsdo>) -> Self {
        TsdoDoc {
            name: String::new(),
            file: Bytes::new(),
            page: page.into(),
            reading: Mutex::new(()),
        }
    }

    /// The page, parsed by `read` (file name, bytes) on first use and shared after, as `AltoText` does. A
    /// second first use waits for the first: call it from the step's own thread, not inside a rayon task.
    pub fn page(
        &self,
        read: impl FnOnce(&str, &[u8]) -> Result<Arc<dyn AnyTsdo>, String>,
    ) -> Result<Arc<dyn AnyTsdo>, String> {
        if let Some(p) = self.page.get() {
            return Ok(p.clone());
        }
        // a reader that panicked left nothing half done
        let _reading = self.reading.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = self.page.get() {
            return Ok(p.clone());
        }
        let p = read(&self.name, &self.file)?;
        Ok(self.page.get_or_init(|| p).clone())
    }

    /// The file's name; empty for a page that came from no file.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The file as it came, parsed or not.
    pub fn bytes(&self) -> &Bytes {
        &self.file
    }

    /// The file's size in bytes; 0 for a page that came from no file.
    pub fn file_len(&self) -> usize {
        self.file.len()
    }

    /// The JSON a writer stores: a JSON file as it came, else the page's own. An error for another format nothing has read yet.
    pub fn to_json(&self) -> Result<Vec<u8>, String> {
        if self.name.ends_with(".json") {
            return Ok(self.file.to_vec());
        }
        match self.page.get() {
            Some(p) => p.to_json(),
            None => Err(format!("{}: no JSON form, nothing has read it", self.name)),
        }
    }
}

/// An ALTO string and its tree, parsed on first use, so the consumers of one wire share one parse.
#[derive(Debug)]
pub struct AltoText {
    text: String,
    tree: OnceLock<Arc<AltoTree>>,
}

impl From<String> for AltoText {
    fn from(text: String) -> Self {
        AltoText {
            text,
            tree: OnceLock::new(),
        }
    }
}

impl std::ops::Deref for AltoText {
    type Target = String;
    fn deref(&self) -> &String {
        &self.text
    }
}

impl Value {
    /// JSON form of a structured value (LayoutRegion has no Serialize; transforms is not ours to edit here).
    /// A document has none: it reaches a service only as text.
    pub fn to_json(&self) -> Option<Json> {
        match self {
            Value::Layout(l) => Some(Json::Array(
                l.iter()
                    .map(
                        |r| serde_json::json!({"label": r.label, "score": r.score, "bbox": r.bbox}),
                    )
                    .collect(),
            )),
            Value::PeroResult(j) | Value::Json(j) => Some((**j).clone()),
            _ => None,
        }
    }

    /// The bytes of a value that came as a file; 0 for what a step made.
    pub fn file_len(&self) -> u64 {
        let n = match self {
            Value::Image(b) => b.len(),
            Value::Alto(s) => s.text.len(),
            Value::Text(s) => s.len(),
            Value::Tsdo(d) => d.file_len(),
            _ => 0,
        };
        n as u64
    }

    /// The document's tree: a `Doc`'s own, or an ALTO string's, parsed on first use and shared after.
    pub fn as_tree(&self) -> Result<Arc<AltoTree>, String> {
        match self {
            Value::Doc(d) => match &**d {
                Doc::Alto(t) => Ok(t.clone()),
            },
            Value::Alto(s) => {
                if let Some(t) = s.tree.get() {
                    return Ok(t.clone());
                }
                let t = Arc::new(tree::parse(s)?);
                // else the run's own count of its parses would miss this one
                if !tree::counted() {
                    return Ok(t);
                }
                // a racing consumer may have set it first; both get the stored tree
                Ok(s.tree.get_or_init(|| t).clone())
            }
            _ => Err("not a document".into()),
        }
    }

    /// The ALTO XML of a document value, as the writers store it (a tree gets the declaration every transform wrote before it).
    pub fn alto_xml(&self) -> Option<String> {
        match self {
            Value::Alto(s) => Some(s.text.clone()),
            Value::Doc(d) => match &**d {
                Doc::Alto(t) => {
                    let mut out = String::from(XML_DECL);
                    tree::ser(t, &mut out);
                    Some(out)
                }
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_alto_string_parses_once_and_shares() {
        let v = Value::Alto(Arc::new(String::from("<alto><Layout/></alto>").into()));
        let (a, b) = (v.clone(), v);
        let (ta, tb) = (a.as_tree().unwrap(), b.as_tree().unwrap());
        // one tree for both consumers is one parse
        assert!(Arc::ptr_eq(&ta, &tb));
        assert_eq!(ta.kids[0].name, "Layout");
        // a different string with the same text is a different document
        let c = Value::Alto(Arc::new(String::from("<alto><Layout/></alto>").into()));
        assert!(!Arc::ptr_eq(&ta, &c.as_tree().unwrap()));
    }

    #[test]
    fn doc_clone_shares_the_tree() {
        let v = Value::Doc(Arc::new(Doc::Alto(Arc::new(AltoTree::new("alto")))));
        assert!(Arc::ptr_eq(
            &v.as_tree().unwrap(),
            &v.clone().as_tree().unwrap()
        ));
        assert_eq!(
            v.alto_xml().as_deref(),
            Some("<?xml version='1.0' encoding='UTF-8'?>\n<alto/>")
        );
        assert!(v.to_json().is_none());
    }

    struct Page(&'static str);
    impl AnyTsdo for Page {
        fn to_json(&self) -> Result<Vec<u8>, String> {
            Ok(self.0.into())
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn a_tsdo_file_is_read_once_and_shared() {
        let doc = TsdoDoc::from_file("p1.cbor".into(), Bytes::from_static(b"abc"));
        assert_eq!(doc.file_len(), 3);
        // a failed read is not kept
        assert_eq!(
            doc.page(|_, _| Err("broken".into())).err().unwrap(),
            "broken"
        );
        assert!(doc.to_json().unwrap_err().contains("p1.cbor"));
        let a = doc
            .page(|name, bytes| {
                assert_eq!((name, bytes), ("p1.cbor", &b"abc"[..]));
                Ok(Arc::new(Page("{}")))
            })
            .unwrap();
        let b = doc.page(|_, _| panic!("read twice")).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert!(a.as_any().is::<Page>());
        assert_eq!(doc.to_json().unwrap(), b"{}");
    }

    #[test]
    fn two_first_uses_at_once_parse_it_once() {
        let doc = TsdoDoc::from_file("p1.cbor".into(), Bytes::from_static(b"abc"));
        // a panic in the reader is that use's own
        let boom = std::panic::AssertUnwindSafe(|| doc.page(|_, _| panic!("broken")).is_ok());
        assert!(std::panic::catch_unwind(boom).is_err());
        let reads = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    doc.page(|_, _| {
                        reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        Ok(Arc::new(Page("{}")))
                    })
                    .unwrap();
                });
            }
        });
        assert_eq!(reads.into_inner(), 1);
    }

    #[test]
    fn a_tsdo_page_needs_no_file_and_a_json_file_is_its_own_json() {
        let made = TsdoDoc::from_page(Arc::new(Page("{\"p\":1}")));
        assert_eq!(made.file_len(), 0);
        assert!(made.page(|_, _| panic!("there is no file")).is_ok());
        assert_eq!(made.to_json().unwrap(), b"{\"p\":1}");
        let file = TsdoDoc::from_file("p1.tsdo.json".into(), Bytes::from_static(b"{ }"));
        assert_eq!(file.to_json().unwrap(), b"{ }");
        // it has no JSON value and no ALTO, so a writer that knows neither refuses it
        let v = Value::Tsdo(Arc::new(file));
        assert!(v.to_json().is_none() && v.alto_xml().is_none() && v.as_tree().is_err());
    }

    #[test]
    fn a_file_has_an_extension_from_the_list_and_a_limit() {
        let ok = FileData::new("PDF", Bytes::from_static(b"x")).unwrap();
        assert_eq!((ok.ext(), ok.media_type()), ("pdf", "application/pdf"));
        for bad in ["exe", "", "../x", "pdf/", "p.df", "jsonl"] {
            assert!(
                FileData::new(bad, Bytes::from_static(b"x")).is_err(),
                "{bad}"
            );
        }
        assert!(FileData::new("pdf", Bytes::new()).is_err());
        assert!(FileData::new("pdf", Bytes::from(vec![0u8; MAX_FILE_BYTES])).is_ok());
        assert!(FileData::new("pdf", Bytes::from(vec![0u8; MAX_FILE_BYTES + 1])).is_err());
    }
}
