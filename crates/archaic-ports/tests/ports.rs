use archaic_ports::*;
use serde_json::{from_value, json, to_value};

fn sample() -> Lines {
    let reading = |slot, text: &str, source: Option<&str>, wc| Reading {
        slot,
        text: text.into(),
        source: source.map(Into::into),
        wc,
    };
    Lines {
        lines: vec![Line {
            id: "l1".into(),
            source: Some("pero".into()),
            words: vec![Word {
                readings: vec![
                    reading(0, "había", None, 0.4985),
                    reading(2, "habia", Some("qwen"), 0.1 + 0.2),
                ],
                locked: true,
            }],
        }],
    }
}

#[test]
fn lines_json_shape_is_stable() {
    let json = serde_json::to_string(&sample()).unwrap();
    assert_eq!(json, include_str!("fixtures/lines.json").trim());
    assert_eq!(serde_json::from_str::<Lines>(&json).unwrap(), sample());
}

#[test]
fn unknown_fields_are_ignored() {
    let l: Line = from_value(json!({"id": "l1", "words": [], "x": 1})).unwrap();
    assert_eq!((l.id.as_str(), l.source), ("l1", None));
}

#[test]
fn inline_over_cap_is_refused() {
    let of = |n| to_value(Inline::try_from(vec![7u8; n])?).map_err(|e| e.to_string());
    let e = of(INLINE_MAX + 1).unwrap_err();
    assert_eq!(e, "inline bytes over 65536: send it by uri");
    let full = of(INLINE_MAX).unwrap();
    assert_eq!(from_value::<Inline>(full).unwrap().bytes().len(), 65_536);
    // from the wire too, and without decoding what is far too long
    for n in [INLINE_MAX + 1, 10 * INLINE_MAX] {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(vec![7u8; n]);
        let e = from_value::<Inline>(json!(b64)).unwrap_err().to_string();
        assert!(e.contains("send it by uri"), "{e}");
    }
    assert!(from_value::<Inline>(json!("no base64!")).is_err());
}

#[test]
fn image_ref_must_be_https() {
    for bad in [
        "file:///etc/passwd",
        "http://store.example/a.jpg",
        "https://",
        "",
    ] {
        assert!(
            from_value::<ImageRef>(json!({"uri": bad})).is_err(),
            "{bad}"
        );
        assert!(from_value::<AltoRef>(json!({"uri": bad})).is_err(), "{bad}");
    }
    let ok = json!({"uri": "https://store.example/a.jpg", "sha256": null});
    assert_eq!(
        to_value(from_value::<ImageRef>(ok.clone()).unwrap()).unwrap(),
        ok
    );
}

/// JSON has no NaN: written as `null` it would fail far from the function that made it.
#[test]
fn a_probability_that_is_no_number_is_refused_when_written() {
    let mut l = sample();
    l.lines[0].words[0].readings[1].wc = f64::NAN;
    let e = serde_json::to_string(&l).unwrap_err().to_string();
    assert!(e.contains("wc is NaN"), "{e}");
}

#[test]
fn port_kinds() {
    let kinds = [
        Lines::KIND,
        ImageRef::KIND,
        Table::KIND,
        Vec::<Table>::KIND,
        serde_json::Value::KIND,
    ];
    assert_eq!(kinds, ["pool", "image", "json", "json", "json"]);
}
