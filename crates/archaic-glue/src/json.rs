//! JSON as a call takes it: the same value in every program, or an error. serde_json has features (the order of keys, how numbers are kept) that any crate
//! of a program can switch on for all of it, and the two tiers are two programs.
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;

/// A whole number that no 64 bits hold. The parser would make the nearest float of it, which is another number.
fn too_long(json: &[u8]) -> Option<&str> {
    let is = |i: usize, set: &[u8]| json.get(i).is_some_and(|b| set.contains(b));
    let mut i = 0;
    while i < json.len() {
        if json[i] == b'"' {
            i += 1;
            while i < json.len() && json[i] != b'"' {
                i += if json[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
        } else if is(i, b"-0123456789") {
            let start = i;
            while is(i, b"+-.eE0123456789") {
                i += 1;
            }
            let number = std::str::from_utf8(&json[start..i]).unwrap_or_default();
            let whole = !number.contains(['.', 'e', 'E']);
            let fits = number.parse::<i64>().is_ok() || number.parse::<u64>().is_ok();
            // `1-2` is no number; the parser says so
            if whole
                && !fits
                && number
                    .trim_start_matches('-')
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            {
                return Some(number);
            }
        } else {
            i += 1;
        }
    }
    None
}

/// A value with its keys in order and none of them twice.
struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Build).map(Strict)
    }
}

struct Build;

impl<'de> Visitor<'de> for Build {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "JSON")
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        let mut out = vec![];
        while let Some(Strict(v)) = a.next_element()? {
            out.push(v);
        }
        Ok(out.into())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        let mut out = BTreeMap::new();
        while let Some(k) = a.next_key::<String>()? {
            if out.contains_key(&k) {
                return Err(A::Error::custom(format!("`{k}` is there twice")));
            }
            let Strict(v) = a.next_value()?;
            out.insert(k, v);
        }
        Ok(Value::Object(out.into_iter().collect::<Map<_, _>>()))
    }
}

pub fn read(json: &[u8]) -> Result<Value, String> {
    if let Some(n) = too_long(json) {
        return Err(format!(
            "{n} is a whole number that 64 bits can't hold: send it as a text"
        ));
    }
    let v = serde_json::from_slice::<Strict>(json);
    v.map(|v| v.0).map_err(|e| e.to_string())
}

/// With serde_json's `arbitrary_precision` a number keeps the text it came with, `1.50`: in this program and not in the other tier.
pub fn check_numbers() -> Result<(), String> {
    let v = serde_json::from_str("1.50")
        .unwrap_or(Value::Null)
        .to_string();
    match v.as_str() == "1.5" {
        true => Ok(()),
        false => Err("a crate of this program switches on `arbitrary_precision` of serde_json: glue functions can't be used with it".into()),
    }
}

/// The keys of all objects in order.
pub fn sorted(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let m: BTreeMap<_, _> = m.into_iter().map(|(k, v)| (k, sorted(v))).collect();
            Value::Object(m.into_iter().collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
        v => v,
    }
}

/// Whether a float is this number and not one beside it.
pub fn is_float(v: &Value) -> bool {
    let same = |n: i128| n as f64 as i128 == n;
    let whole = v.as_i64().map(i128::from).or(v.as_u64().map(i128::from));
    whole.is_none_or(same)
}

/// A whole number, also when it is written `1.0`.
pub fn whole(v: &Value) -> Option<i64> {
    let exact = |f: f64| f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_992.0;
    v.as_i64().or_else(|| {
        v.as_f64()
            .filter(|f| v.is_f64() && exact(*f))
            .map(|f| f as i64)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
            r#""\"#,
        ] {
            assert_eq!(too_long(fine.as_bytes()), None, "{fine}");
        }
        let long = "18446744073709551616";
        assert_eq!(too_long(long.as_bytes()), Some(long));
        assert_eq!(
            too_long(b"{\"a\": [1, -9223372036854775809]}"),
            Some("-9223372036854775809")
        );
        assert_eq!(too_long(b"[\"x\\\\\", 18446744073709551616]"), Some(long));
    }

    #[test]
    fn a_long_row_of_digits_takes_no_time() {
        let digits = "1".repeat(1 << 20);
        for json in [
            format!("\"{digits}\""),
            format!("0.{digits}"),
            format!("[{}1]", "1,".repeat(1 << 19)),
        ] {
            let start = std::time::Instant::now();
            assert_eq!(too_long(json.as_bytes()), None);
            assert!(start.elapsed().as_secs() < 2);
        }
    }

    #[test]
    fn keys_are_in_order_and_come_once() {
        let v = read(br#"{"z": 1, "a": {"y": [1.5, -1, null, true, "x"], "b": 2}}"#).unwrap();
        assert_eq!(
            v.to_string(),
            r#"{"a":{"b":2,"y":[1.5,-1,null,true,"x"]},"z":1}"#
        );
        assert!(
            read(br#"[{"a": 1, "a": 1}]"#)
                .unwrap_err()
                .contains("`a` is there twice")
        );
        assert!(read(b"{} x").is_err() && read(b"").is_err());
    }

    /// Fails when a crate of this workspace switches it on.
    #[test]
    fn arbitrary_precision_is_off() {
        assert_eq!(check_numbers(), Ok(()));
    }
}
