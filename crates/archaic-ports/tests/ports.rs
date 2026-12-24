use archaic_ports::*;
use serde_json::{Value, from_value, json, to_value};

fn sample() -> Lines {
    let mut second = Reading::new(2, "habia", 0.1 + 0.2);
    second.source = Some("qwen".into());
    let mut word = Word::new(vec![Reading::new(0, "había", 0.4985), second]);
    word.locked = true;
    let mut line = Line::new("l1", vec![word]);
    line.source = Some("pero".into());
    Lines::new(vec![line])
}

/// Numbers with all their digits, always the same ones.
fn floats() -> impl Iterator<Item = f64> {
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    std::iter::repeat_with(move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 11) as f64 / (1u64 << 53) as f64
    })
}

#[test]
fn every_number_comes_back_as_it_was() {
    let changed = floats().take(200_000).filter(|wc| {
        let json = serde_json::to_string(&Reading::new(0, "", *wc)).unwrap();
        let back: Reading = serde_json::from_str(&json).unwrap();
        back.wc.to_bits() != wc.to_bits()
    });
    assert_eq!(changed.count(), 0);
}

#[test]
fn lines_json_shape_is_stable() {
    let json = serde_json::to_string(&sample()).unwrap();
    assert_eq!(json, include_str!("fixtures/lines.json").trim());
    assert_eq!(serde_json::from_str::<Lines>(&json).unwrap(), sample());
}

/// A function built today meets a page of tomorrow: it gives back what it does not know.
#[test]
fn unknown_fields_are_kept_everywhere() {
    let link = json!({"uri": "https://store.example/a", "sha256": null, "x": [1]});
    let keeps = |v: Value, back: Value| assert_eq!(v, back);
    macro_rules! same {
        ($($t:ty: $v:tt,)*) => { $({ let v = json!($v); keeps(v.clone(), to_value(from_value::<$t>(v).unwrap()).unwrap()) })* };
    }
    same! {
        Lines: {"x": 1, "lines": [{"id": "l", "source": null, "x": {"y": null}, "words": [{"x": "z", "locked": false, "readings": [
            {"slot": 0, "text": "a", "source": null, "wc": 0.5, "x": 18446744073709551615u64}]}]}]},
        Regions: {"x": 1, "regions": [{"id": "r", "kind": "text", "class": null, "polygon": [[-1, 2]], "x": 1.5}]},
        PageRef: {"x": 1, "page_id": "p", "width": 1, "height": 2, "image": link},
        Vec<Table>: [{"x": 1, "id": "t", "rows": 1, "cols": 1, "cells": [{"row": 0, "col": 0, "row_span": 1, "col_span": 1, "line_ids": [], "x": 1}]}],
    }
}

#[test]
fn an_image_is_a_link_in_json_and_has_its_bytes_from_the_host() {
    let link = json!({"uri": "https://store.example/a.jpg", "sha256": null});
    let page = json!({"page_id": "p", "width": 1, "height": 1, "image": link});
    let read = || {
        (
            from_value::<ImageRef>(link.clone()).unwrap(),
            from_value::<PageRef>(page.clone()).unwrap(),
        )
    };
    let none = |i: &ImageRef| {
        assert!(
            i.bytes()
                .unwrap_err()
                .contains("did not come with the call")
        )
    };
    none(&read().0);
    none(&read().1.image.unwrap());
    let fetched: Fetched = [(
        "https://store.example/a.jpg".to_string(),
        [0xff, 0xd8, 0][..].into(),
    )]
    .into();
    let (image, _) = with_images(fetched.clone(), read);
    assert_eq!(image.bytes(), Ok(&[0xff, 0xd8, 0][..]));
    // never in what is written or shown
    assert_eq!(to_value(&image).unwrap(), link);
    assert_eq!(
        format!("{image:?}"),
        "ImageRef(https://store.example/a.jpg, bytes: Some(3))"
    );
    // the next call starts without them, also after a panic
    none(&read().0);
    let panics = std::panic::catch_unwind(|| with_images(fetched, || panic!("x")));
    assert!(panics.is_err());
    none(&read().0);
    let e = from_value::<ImageRef>(json!({"uri": "https://store.example/a.jpg", "bytes": "AAAA"}));
    assert!(e.unwrap_err().to_string().contains("sent as a link"));
    let schema = serde_json::to_string(&schemars::schema_for!(ImageRef)).unwrap();
    assert!(!schema.contains("bytes\""), "{schema}");
}

/// Two fields of one name: some readers take the first and some the last.
#[test]
fn rest_never_stands_for_a_field_of_the_type() {
    let mut l = Line::new("l1", vec![]);
    l.rest.insert("id".into(), json!("other"));
    let e = to_value(&l).unwrap_err().to_string();
    assert!(e.contains("`rest` holds `id`"), "{e}");
    let mut i = ImageRef::new("https://store.example/a").unwrap();
    i.rest.insert("uri".into(), json!("http://x"));
    assert!(serde_json::to_string(&i).is_err());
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
    }
    assert!(ImageRef::new("http://x").is_err());
    let ok = json!({"uri": "https://store.example/a.jpg", "sha256": null});
    assert_eq!(
        to_value(from_value::<ImageRef>(ok.clone()).unwrap()).unwrap(),
        ok
    );
}

#[test]
fn a_probability_is_from_0_to_1() {
    for bad in [f64::NAN, f64::INFINITY, -0.1, 1.000_000_1] {
        let e = serde_json::to_string(&Reading::new(0, "a", bad)).unwrap_err();
        assert!(e.to_string().contains(&format!("wc is {bad}")), "{e}");
    }
    let e = serde_json::from_str::<Reading>(r#"{"slot": 0, "text": "a", "wc": 1.5}"#);
    assert!(e.unwrap_err().to_string().contains("wc is 1.5"));
}

#[test]
fn port_kinds() {
    let kinds = [
        Lines::KIND,
        ImageRef::KIND,
        Table::KIND,
        Vec::<Table>::KIND,
        Value::KIND,
        Option::<ImageRef>::KIND,
    ];
    assert_eq!(kinds, ["pool", "image", "json", "json", "json", "image"]);
}
