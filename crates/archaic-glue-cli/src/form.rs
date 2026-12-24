//! The body of a call that brings images: `multipart/form-data` as the engine writes it (`Request::Multipart`). The params first, then a part for each input, an
//! image as its file and anything else as JSON. The function never fetches an image, so it has no use for a network.
use crate::program::Signature;
use archaic_glue::{GlueError, IMAGES_MAX, JSON_MAX, sent_with_the_call};
use memchr::memmem;
use serde_json::value::RawValue;
use std::collections::BTreeMap;

/// What a call has: inputs and params as JSON, and the images by their links.
#[derive(Debug, PartialEq)]
pub struct Call {
    pub inputs: Vec<u8>,
    pub params: Vec<u8>,
    pub images: Vec<(String, Vec<u8>)>,
}

fn bad(field: &str, message: impl Into<String>) -> GlueError {
    GlueError::Input {
        // a name can be as long as the body
        field: format!("/{}", field.chars().take(64).collect::<String>()),
        message: message.into(),
    }
}

/// `multipart/form-data; boundary=...`
pub fn boundary(kind: &str) -> Option<&str> {
    let (what, rest) = kind.split_once(';')?;
    let same = what.trim().eq_ignore_ascii_case("multipart/form-data");
    let mut words = rest.split(';').map(str::trim);
    let b = words
        .find_map(|w| w.strip_prefix("boundary="))?
        .trim_matches('"');
    (same && (1..=70).contains(&b.len())).then_some(b)
}

/// The name in `form-data; name="page"; filename="a.jpg"`. No quote in quotes, and nothing twice: readers don't agree on what either means.
fn name_of(disposition: &str) -> Option<&str> {
    let mut rest = disposition.trim().strip_prefix("form-data")?;
    let (mut name, mut file) = (None, None);
    while !rest.is_empty() {
        let (key, more) = rest.strip_prefix(';')?.trim_start().split_once("=\"")?;
        let (value, more) = more.split_once('"')?;
        let place = match key {
            "name" => &mut name,
            "filename" => &mut file,
            _ => return None,
        };
        if value.contains('\\') || place.replace(value).is_some() {
            return None;
        }
        rest = more.trim_start();
    }
    name
}

/// Name and content of each part. `None` for what is not written as it must be: it is not guessed what was meant.
fn parts<'a>(body: &'a [u8], boundary: &str) -> Option<Vec<(&'a str, &'a [u8])>> {
    let mark = format!("\r\n--{boundary}");
    // the first mark has no line before it
    let mut rest = body.strip_prefix(&mark.as_bytes()[2..])?;
    let mut out = vec![];
    // after the last mark comes the end: an image that holds the mark would arrive cut
    while rest != b"--" && rest != b"--\r\n" {
        let at = memmem::find(rest, b"\r\n\r\n")?;
        let (head, data) = (&rest[..at], &rest[at + 4..]);
        // a part without its empty line would take the next one's
        if memmem::find(head, mark.as_bytes()).is_some() {
            return None;
        }
        let mut name = None;
        for line in std::str::from_utf8(head)
            .ok()?
            .strip_prefix("\r\n")?
            .split("\r\n")
        {
            let (key, value) = line.split_once(':')?;
            if key.eq_ignore_ascii_case("content-disposition")
                && name.replace(name_of(value)?).is_some()
            {
                return None;
            }
        }
        // the line end before the mark was taken for the empty line's: this part would have the next one in it
        if data.starts_with(&mark.as_bytes()[2..]) {
            return None;
        }
        let end = memmem::find(data, mark.as_bytes())?;
        out.push((name?, &data[..end]));
        rest = &data[end + mark.len()..];
    }
    Some(out)
}

/// Reads a form against what the function takes: a part it has no input for, or one that comes twice, is refused by its name.
pub fn call(body: &[u8], boundary: &str, s: &Signature) -> Result<Call, GlueError> {
    let all = parts(body, boundary).ok_or_else(|| bad("", "the form can't be read"))?;
    let Some((("params", params), given)) = all.split_first().map(|(p, g)| (*p, g)) else {
        return Err(bad("", "the first part must be `params`"));
    };
    let mut inputs: BTreeMap<&str, Box<RawValue>> = BTreeMap::new();
    // JSON has the limit it has in a call without images
    let (mut json_bytes, mut image_bytes) = (params.len(), 0);
    let mut images = vec![];
    for (name, data) in given {
        let kind = s.inputs.get(*name);
        let kind = kind.ok_or_else(|| bad(name, "there is no such input"))?;
        let json = if kind == "image" {
            image_bytes += data.len();
            if image_bytes > IMAGES_MAX {
                break;
            }
            let link = sent_with_the_call(name);
            let json = serde_json::json!({"uri": link}).to_string();
            images.push((link, data.to_vec()));
            RawValue::from_string(json)
        } else {
            json_bytes += data.len();
            if json_bytes > JSON_MAX {
                break;
            }
            serde_json::from_slice(data)
        };
        let json = json.map_err(|e| bad(name, e.to_string()))?;
        if inputs.insert(name, json).is_some() {
            return Err(bad(name, "it comes twice"));
        }
    }
    for (bytes, limit_bytes) in [(json_bytes, JSON_MAX), (image_bytes, IMAGES_MAX)] {
        if bytes > limit_bytes {
            return Err(GlueError::TooLarge { limit_bytes });
        }
    }
    let inputs = serde_json::to_vec(&inputs).map_err(GlueError::failed)?;
    Ok(Call {
        inputs,
        params: params.to_vec(),
        images,
    })
}

/// A call as JSON can't bring an image, and a link in it leads nowhere.
pub fn json(inputs: Vec<u8>, params: Vec<u8>, s: &Signature) -> Result<Call, GlueError> {
    if s.takes_an_image() {
        let all: BTreeMap<String, &RawValue> =
            serde_json::from_slice(&inputs).map_err(|e| bad("", e.to_string()))?;
        let given = all
            .iter()
            .filter(|(_, v)| v.get() != "null")
            .map(|(p, _)| p);
        if let Some(p) = given
            .into_iter()
            .find(|p| s.inputs.get(*p).is_some_and(|t| t == "image"))
        {
            return Err(bad(
                p,
                "an image comes with the call, as a part of multipart/form-data",
            ));
        }
    }
    Ok(Call {
        inputs,
        params,
        images: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signature() -> Signature {
        let port = |p: &str, t: &str| (p.to_string(), t.to_string());
        Signature {
            name: "f".into(),
            version: "1.0.0".into(),
            inputs: [port("image", "image"), port("page", "pool")].into(),
            optional: Default::default(),
            outputs: [port("out", "json")].into(),
            params_schema: serde_json::json!({}),
        }
    }

    fn form(all: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = vec![];
        for (name, data) in all {
            out.extend(
                format!("--B\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n").bytes(),
            );
            out.extend(*data);
            out.extend(b"\r\n");
        }
        out.extend(b"--B--\r\n");
        out
    }

    fn read(all: &[(&str, &[u8])]) -> Result<Call, String> {
        call(&form(all), "B", &signature()).map_err(|e| e.to_string())
    }

    #[test]
    fn a_form_is_the_inputs_with_a_link_for_each_image() {
        // bytes that look like the end of a line, and nearly like a mark
        let image = b"\xff\xd8\r\n\r\n--A\r\n--\x00".as_slice();
        let all = read(&[
            ("params", b"{\"a\": 1}"),
            ("image", image),
            ("page", b"{\"n\": 18446744073709551617}"),
        ]);
        let link = "https://call.invalid/image".to_string();
        assert_eq!(all, Ok(Call {
            // a number is handed on as it is written
            inputs: br#"{"image":{"uri":"https://call.invalid/image"},"page":{"n": 18446744073709551617}}"#.to_vec(),
            params: b"{\"a\": 1}".to_vec(),
            images: vec![(link, image.to_vec())],
        }));
        // what is not there the function's own program asks for, if it needs it
        assert_eq!(read(&[("params", b"{}")]).unwrap().inputs, b"{}");
    }

    #[test]
    fn only_the_functions_own_inputs_come_and_each_once() {
        let p: (&str, &[u8]) = ("params", b"{}");
        for (all, why) in [
            (vec![p, ("other", b"1")], "/other: there is no such input"),
            (
                vec![p, ("params", b"{}")],
                "/params: there is no such input",
            ),
            (
                vec![p, ("page", b"1"), ("page", b"2")],
                "/page: it comes twice",
            ),
            (
                vec![p, ("image", b"1"), ("image", b"2")],
                "/image: it comes twice",
            ),
            (vec![("page", b"1"), p], "the first part must be `params`"),
            (vec![], "the first part must be `params`"),
            // JSON that would write a second input
            (vec![p, ("page", b"1, \"image\": 2")], "/page: trailing"),
            (vec![p, ("page", b"")], "/page: EOF"),
            (vec![p, ("page", b"\xff")], "/page"),
        ] {
            let e = read(&all).unwrap_err();
            assert!(e.contains(why), "{why}: {e}");
        }
    }

    #[test]
    fn a_form_that_is_cut_or_damaged_is_refused() {
        let good = form(&[("params", b"{}"), ("page", b"1")]);
        for n in 0..good.len() - 4 {
            assert!(call(&good[..n], "B", &signature()).is_err(), "{n}");
        }
        for bad in [
            &b"--B\r\n\r\n\r\n--B--"[..],
            b"--B\r\nX: name=\"params\"\r\n\r\n{}\r\n--B--",
            b"--B\r\nContent-Disposition: form-data; name=params\r\n\r\n{}\r\n--B--",
        ] {
            assert!(call(bad, "B", &signature()).is_err());
        }
    }

    /// Each of these was read as something else than it says, without an error.
    #[test]
    fn a_form_that_says_two_things_is_refused() {
        let good = "--B\r\nContent-Disposition: form-data; name=\"params\"\r\n\r\n{}\r\n";
        let part = |head: &str| format!("{good}--B\r\n{head}\r\n\r\n1\r\n--B--\r\n");
        let of = |b: String| call(b.as_bytes(), "B", &signature()).map_err(|e| e.to_string());
        let page = "Content-Disposition: form-data; name=\"page\"";
        for head in [
            page.to_string(),
            format!("{page}; filename=\"a; name=x.json\"\r\nContent-Type: application/json"),
            format!("content-type: text/plain\r\n{}", page.to_lowercase()),
        ] {
            assert_eq!(of(part(&head)).unwrap().inputs, b"{\"page\":1}", "{head}");
        }
        for head in [
            // a part without its empty line, which took the next one's
            format!("Content-Disposition: form-data; name=\"image\"\r\n--B\r\n{page}"),
            format!("--B\r\n{page}"),
            format!("\r\n{page}"),
            format!("{page}\r\n{page}"),
            format!("{page}\r\nContent-Disposition: form-data; name=\"image\""),
            format!("{page}; name=\"image\""),
            format!(
                "Content-Disposition: form-data; filename=\"a\"; name=\"b\"; {}",
                &page[32..]
            ),
            "Content-Disposition: form-data; filename=\"a\\\"; name=\"page\"".into(),
            "Content-Disposition: form-data; filename=\"a".to_string() + "\"; name=\"page",
            "Content-Disposition: attachment; name=\"page\"".into(),
            format!("{page} x"),
            format!("{page}\r\nno header"),
        ] {
            assert!(of(part(&head)).is_err(), "{head}");
        }
        // the mark right behind the empty line: the part has no content, and took the next one for it
        let empty = "Content-Disposition: form-data; name=\"image\"\r\n\r\n";
        let all = format!("{good}--B\r\n{empty}--B\r\n{page}\r\n\r\n[1]\r\n--B--");
        assert!(of(all).is_err());
        // an empty image as the engine writes it
        let all = format!("{good}--B\r\n{empty}\r\n--B\r\n{page}\r\n\r\n[1]\r\n--B--");
        let got = of(all).unwrap();
        assert_eq!(got.images[0].1, b"");
        assert_eq!(
            got.inputs,
            br#"{"image":{"uri":"https://call.invalid/image"},"page":[1]}"#
        );
        // an image that holds the last mark would arrive cut
        for more in ["x", "\r\nx", "\r\n\r\n", "\r\n--B--\r\n"] {
            let whole = format!("{good}--B--{more}");
            assert!(of(whole).is_err(), "{more:?}");
        }
        assert!(of(format!("{good}--B--")).is_ok() && of(format!("{good}--B--\r\n")).is_ok());
    }

    #[test]
    fn a_long_name_is_not_told_whole_and_json_has_the_limit_it_has_alone() {
        let p: (&str, &[u8]) = ("params", b"{}");
        let e = read(&[p, (&"é".repeat(1 << 19), b"1")]).unwrap_err();
        assert!(e.len() < 300 && e.contains("no such input"), "{}", e.len());
        let page = vec![b' '; JSON_MAX];
        let e = read(&[p, ("page", &page)]).unwrap_err();
        assert!(
            e.contains("larger than") || e.contains("MiB") || e.contains(&JSON_MAX.to_string()),
            "{e}"
        );
        assert!(read(&[p, ("image", &page)]).is_ok());
    }

    #[test]
    fn the_mark_is_named_in_the_kind_of_the_body() {
        assert_eq!(boundary("multipart/form-data; boundary=abc"), Some("abc"));
        assert_eq!(
            boundary("Multipart/Form-Data; charset=x; boundary=\"a b\""),
            Some("a b")
        );
        for no in [
            "application/json",
            "multipart/form-data",
            "multipart/form-data; boundary=",
            "text/plain; boundary=a",
        ] {
            assert_eq!(boundary(no), None, "{no}");
        }
    }

    #[test]
    fn a_call_as_json_brings_no_image() {
        let of = |v: &str| json(v.into(), vec![], &signature()).map_err(|e| e.to_string());
        assert!(of(r#"{"page": 1}"#).is_ok() && of(r#"{"page": 1, "image": null}"#).is_ok());
        let e = of(r#"{"page": 1, "image": {"uri": "https://x/y"}}"#).unwrap_err();
        assert!(e.contains("/image: an image comes with the call"), "{e}");
    }
}
