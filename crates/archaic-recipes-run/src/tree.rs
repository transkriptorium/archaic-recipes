//! The ALTO element tree as lxml holds it (text and tail per element), with its parse and serialise: what `pero_to_tree` builds and a merge edits.

#[derive(Clone, Debug, PartialEq)]
pub struct El {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub tail: String,
    pub kids: Vec<El>,
    /// lxml writes `<a></a>` for a text set to the empty string (not `<a/>`).
    pub open: bool,
}

impl El {
    pub fn new(name: &str) -> Self {
        El {
            name: name.into(),
            attrs: vec![],
            text: String::new(),
            tail: String::new(),
            kids: vec![],
            open: false,
        }
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.as_str())
    }
    pub fn set(&mut self, k: &str, v: impl Into<String>) {
        let v = v.into();
        match self.attrs.iter_mut().find(|(a, _)| a == k) {
            Some(a) => a.1 = v,
            None => self.attrs.push((k.into(), v)),
        }
    }
}

fn xml_err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn parse(s: &str) -> Result<El, String> {
    use quick_xml::events::{BytesStart, Event};
    fn open(e: &BytesStart) -> Result<El, String> {
        let mut el = El::new(e.name().0);
        for a in e.attributes() {
            let a = a.map_err(xml_err)?;
            el.attrs.push((
                a.key.0.to_string(),
                a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map_err(xml_err)?
                    .into_owned(),
            ));
        }
        Ok(el)
    }
    fn text(stack: &mut [El], t: &str) {
        if let Some(top) = stack.last_mut() {
            match top.kids.last_mut() {
                Some(k) => k.tail.push_str(t),
                None => top.text.push_str(t),
            }
        }
    }
    fn close(stack: &mut [El], root: &mut Option<El>, el: El) {
        match stack.last_mut() {
            Some(p) => p.kids.push(el),
            None => *root = Some(el),
        }
    }
    let mut rd = quick_xml::Reader::from_str(s);
    let (mut stack, mut root): (Vec<El>, Option<El>) = (vec![], None);
    loop {
        match rd.read_event().map_err(xml_err)? {
            Event::Start(e) => stack.push(open(&e)?),
            Event::Empty(e) => close(&mut stack, &mut root, open(&e)?),
            Event::End(_) => {
                let el = stack.pop().ok_or_else(|| xml_err("unbalanced end tag"))?;
                close(&mut stack, &mut root, el);
            }
            Event::Text(t) => text(&mut stack, &t.xml10_content()),
            Event::CData(t) => text(&mut stack, &t.xml10_content()),
            Event::GeneralRef(r) => {
                let name: &str = r.as_ref();
                let ch = match r.resolve_char_ref().map_err(xml_err)? {
                    Some(c) => c,
                    None => match name {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "quot" => '"',
                        "apos" => '\'',
                        n => return Err(xml_err(format!("unknown entity &{n};"))),
                    },
                };
                text(&mut stack, &ch.to_string());
            }
            Event::Eof => break,
            _ => {}
        }
    }
    root.ok_or_else(|| xml_err("no root element"))
}

fn esc(s: &str, attr: bool, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            '"' if attr => out.push_str("&quot;"),
            '\n' if attr => out.push_str("&#10;"),
            '\t' if attr => out.push_str("&#9;"),
            c => out.push(c),
        }
    }
}

pub fn ser(e: &El, out: &mut String) {
    out.push('<');
    out.push_str(&e.name);
    // lxml writes namespace declarations before ordinary attributes
    let (ns, plain): (Vec<_>, Vec<_>) = e
        .attrs
        .iter()
        .partition(|(k, _)| k == "xmlns" || k.starts_with("xmlns:"));
    for (k, v) in ns.into_iter().chain(plain) {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        esc(v, true, out);
        out.push('"');
    }
    if e.text.is_empty() && e.kids.is_empty() && !e.open {
        out.push_str("/>");
        return;
    }
    out.push('>');
    esc(&e.text, false, out);
    for k in &e.kids {
        ser(k, out);
        esc(&k.tail, false, out);
    }
    out.push_str("</");
    out.push_str(&e.name);
    out.push('>');
}
