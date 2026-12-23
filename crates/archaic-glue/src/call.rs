//! One call, bytes in and bytes out: the same path in the host's process and in a service, so that moving a function changes no output.
use crate::{GlueError, Params, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Once;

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

/// A whole number that no 64 bits hold. The parser would make the nearest float of it, which is another number.
fn too_long(json: &[u8]) -> Option<&str> {
    let (mut rest, mut quoted) = (json, false);
    while let Some((c, more)) = rest.split_first() {
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        match c {
            b'\\' if quoted => rest = more.get(1..).unwrap_or_default(),
            b'"' => (rest, quoted) = (more, !quoted),
            _ if digits > 0 && !quoted => {
                // the digits after a point or an exponent are not whole numbers
                let at = json.len() - rest.len();
                let before = json[..at].last();
                let part = before.is_some_and(|b| b".eE+".contains(b));
                let after = rest.get(digits).is_some_and(|b| b".eE".contains(b));
                let text = std::str::from_utf8(&rest[..digits]).unwrap_or_default();
                let fits = match before {
                    Some(b'-') => format!("-{text}").parse::<i64>().is_ok(),
                    _ => text.parse::<u64>().is_ok(),
                };
                let exponent = before == Some(&b'-')
                    && at.checked_sub(2).is_some_and(|i| b"eE".contains(&json[i]));
                if !fits && !part && !after && !exponent {
                    return Some(text);
                }
                rest = &rest[digits..];
            }
            _ => rest = more,
        }
    }
    None
}

fn inputs<T: DeserializeOwned>(json: &[u8]) -> Result<T, GlueError> {
    let bad = |field: String, message: String| GlueError::Input { field, message };
    if let Some(n) = too_long(json) {
        let why = format!("{n} is a whole number that 64 bits can't hold: send it as a text");
        return Err(bad("/".into(), why));
    }
    let mut de = serde_json::Deserializer::from_slice(json);
    let v = serde_path_to_error::deserialize(&mut de)
        .map_err(|e| bad(pointer(e.path()), e.inner().to_string()))?;
    de.end().map_err(|e| bad("/".into(), e.to_string()))?;
    Ok(v)
}

/// The keys of all objects in order. serde_json keeps them as they come or sorts them, as some crate of the program wishes, and a service is another
/// program than the host.
fn sorted(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut m: Vec<_> = m.into_iter().map(|(k, v)| (k, sorted(v))).collect();
            m.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(m.into_iter().collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
        v => v,
    }
}

thread_local!(static INSIDE: Cell<bool> = const { Cell::new(false) });

/// Runs `f` and gives the text of its panic. That text can quote a page, so the log of the program gets only the place.
fn quiet<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            match (INSIDE.get(), info.location()) {
                (true, Some(at)) => eprintln!("a glue function panicked at {at}"),
                (true, None) => eprintln!("a glue function panicked"),
                (false, _) => before(info),
            }
        }));
    });
    INSIDE.set(true);
    let r = catch_unwind(AssertUnwindSafe(f));
    INSIDE.set(false);
    r.map_err(|p| {
        let text = p.downcast_ref::<&str>().map(|s| s.to_string());
        let text = text.or_else(|| p.downcast_ref::<String>().cloned());
        text.unwrap_or_else(|| "without a text".into())
    })
}

pub fn call<I: DeserializeOwned, P: Params, O: Serialize>(
    json: &[u8],
    given: &[u8],
    f: impl FnOnce(I, &P) -> Result<O, GlueError>,
) -> Result<Vec<u8>, GlueError> {
    let given: P = params::read(given)?;
    let ins = inputs(json)?;
    // the same answer in both tiers, instead of a broken page here and a broken connection there
    let out = quiet(|| f(ins, &given));
    let out = out.map_err(|e| GlueError::failed(format!("the function panicked: {e}")))??;
    let out = serde_json::to_value(&out).map(sorted);
    let out = out.and_then(|v| serde_json::to_vec(&v));
    out.map_err(|e| GlueError::failed(format!("its output: {e}")))
}

#[cfg(test)]
mod tests {
    use super::too_long;

    #[test]
    fn whole_numbers_over_64_bits_are_seen_and_nothing_else() {
        for fine in [
            "18446744073709551615",
            "[-9223372036854775808, 0.12345678901234567890123]",
            r#"{"a\"99999999999999999999999": "99999999999999999999999\\", "b": 1}"#,
            "1e99999999999999999999999",
            "1.5E-99999999999999999999999",
            "99999999999999999999999.5",
            "1e+99999999999999999999999",
        ] {
            assert_eq!(too_long(fine.as_bytes()), None, "{fine}");
        }
        let long = "18446744073709551616";
        assert_eq!(too_long(long.as_bytes()), Some(long));
        assert_eq!(
            too_long(b"{\"a\": [1, -9223372036854775809]}"),
            Some("9223372036854775809")
        );
        assert_eq!(too_long(b"[\"x\\\\\", 18446744073709551616]"), Some(long));
    }
}
