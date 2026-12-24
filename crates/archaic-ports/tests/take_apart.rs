//! Whatever a port type keeps without knowing it can be nested without end, and `take_apart` has to give it out. It lists the fields by hand, so this looks for one
//! that was forgotten: a mark goes into every object of a sample, and each that is still there has to come out.
use archaic_ports::{ImageRef, Inline, Lines, PageRef, Port, Regions, Table};
use serde_json::{Value, json};

fn mark(v: &mut Value, n: &mut usize) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(|v| mark(v, n)),
        Value::Object(m) => {
            m.values_mut().for_each(|v| mark(v, n));
            m.insert("zz new".into(), json!(["mark"]));
            *n += 1;
        }
        _ => {}
    }
}

fn marks(v: &Value) -> usize {
    v.to_string().matches("mark").count()
}

/// `sample` has every object that the type can have.
fn all_come_out<T: Port>(mut sample: Value) {
    let mut n = 0;
    mark(&mut sample, &mut n);
    for (what, v) in [("one", json!(sample)), ("a list", json!([sample, sample]))] {
        let (there, out) = match v.is_array() {
            false => apart(serde_json::from_value::<T>(v).unwrap()),
            true => apart(serde_json::from_value::<Vec<Option<T>>>(v).unwrap()),
        };
        let wanted = if what == "one" { n } else { 2 * n };
        assert_eq!(
            (there, out),
            (wanted, wanted),
            "{}: {what}",
            std::any::type_name::<T>()
        );
    }
}

/// The marks the value has when it is written, and those it gives out.
fn apart(v: impl Port) -> (usize, usize) {
    let there = marks(&serde_json::to_value(&v).unwrap());
    let mut out = vec![];
    v.take_apart(&mut out);
    (there, out.iter().map(marks).sum())
}

#[test]
fn every_field_of_unknown_content_comes_out() {
    let word = json!({"readings": [{"slot": 0, "text": "a", "wc": 0.5}, {"slot": 1, "text": "b", "wc": 0.1}]});
    all_come_out::<Lines>(
        json!({"lines": [{"id": "l1", "words": [word, word]}, {"id": "l2", "words": []}]}),
    );
    all_come_out::<Regions>(
        json!({"regions": [{"id": "r", "kind": "text", "polygon": [[0, 0], [1, 1]]}]}),
    );
    all_come_out::<PageRef>(
        json!({"page_id": "p", "width": 1, "height": 2, "image": {"uri": "https://call.invalid/image"}}),
    );
    let cell = json!({"row": 0, "col": 0, "row_span": 1, "col_span": 1, "line_ids": ["l1"]});
    all_come_out::<Table>(json!({"id": "t", "rows": 1, "cols": 2, "cells": [cell, cell]}));
    all_come_out::<ImageRef>(json!({"uri": "https://call.invalid/image"}));
    all_come_out::<Value>(json!({"any": [{"thing": {}}]}));
    // it holds bytes
    assert_eq!(
        apart(serde_json::from_value::<Inline>(json!("AAAA")).unwrap()),
        (0, 0)
    );
}
