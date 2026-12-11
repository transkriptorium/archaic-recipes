use crate::TransformError;

const V2NS: &str = "http://www.loc.gov/standards/alto/ns-v2#";
const V4NS: &str = "http://www.loc.gov/standards/alto/ns-v4#";
const XSI: &str = "xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"";

/// Port of `alto_layout.to_v4`: re-namespace ns-v2 ALTO to v4.4 and set xsi:schemaLocation (string edits, content unchanged).
pub fn alto_to_v4(alto: &str) -> Result<String, TransformError> {
    let mut s = alto.replace(V2NS, V4NS);
    let loc =
        format!("xsi:schemaLocation=\"{V4NS} http://www.loc.gov/standards/alto/v4/alto-4-4.xsd\"");
    const KEY: &str = "xsi:schemaLocation=\"";
    if s.contains(KEY) {
        let mut out = String::with_capacity(s.len());
        let mut rest = s.as_str();
        while let Some(i) = rest.find(KEY) {
            out.push_str(&rest[..i]);
            out.push_str(&loc);
            let after = &rest[i + KEY.len()..];
            rest = after.find('"').map_or("", |j| &after[j + 1..]);
        }
        out.push_str(rest);
        s = out;
    } else if let Some(i) = find_alto_tag(&s) {
        s.insert_str(i + "<alto".len(), &format!(" {loc}"));
    }
    if !s.contains("xmlns:xsi=") {
        s = s.replacen("<alto ", &format!("<alto {XSI} "), 1);
    }
    Ok(s)
}

/// Offset of the first `<alto` followed by a non-word char (regex `<alto\b`).
fn find_alto_tag(s: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = s[from..].find("<alto") {
        let at = from + i;
        match s[at + 5..].chars().next() {
            Some(c) if c.is_alphanumeric() || c == '_' => from = at + 5,
            _ => return Some(at),
        }
    }
    None
}
