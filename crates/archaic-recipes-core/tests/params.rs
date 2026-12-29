use archaic_recipes_core::*;
use serde_json::json;

const R: &str = r#"
name: demo
version: 1
meter: page
params:
  - {name: on, type: bool, default: true, doc: "run the middle step"}
  - {name: n, type: int, default: 600, min: 1, max: 1000, doc: "a count"}
  - {name: f, type: float, default: 0.0, min: 0, max: 1, doc: "a fraction"}
  - {name: mode, type: enum, default: plain, values: [plain, fancy], doc: "a mode"}
inputs:
  - {name: page, type: image}
outputs:
  - {name: alto, type: alto, wire: last.alto}
nodes:
  - {id: first, name: t, inputs: {image: input.page}, outputs: {alto: alto}}
  - id: mid
    name: t
    when: ${params.on}
    params: {n: "${params.n}", f: "${params.f}", mode: "${params.mode}", nested: {k: ["${params.n}"]}, fixed: x}
    inputs: {alto: first.alto}
    outputs: {alto: alto}
  - {id: last, name: t, inputs: {alto: mid.alto}, outputs: {alto: alto}}
"#;

fn recipe() -> Recipe {
    Recipe::from_yaml(R).unwrap()
}

fn node<'a>(r: &'a Recipe, id: &str) -> &'a Node {
    r.nodes.iter().find(|n| n.id == id).unwrap()
}

#[test]
fn declarations_are_public() {
    let r = recipe();
    let names: Vec<_> = r.params().iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["on", "n", "f", "mode"]);
    assert_eq!(r.params()[3].values.as_deref().unwrap(), ["plain", "fancy"]);
    assert_eq!(r.params()[0].doc.get("en"), "run the middle step");
}

#[test]
fn defaults_fill_what_is_not_given_and_substitution_is_typed() {
    let r = recipe()
        .resolve(&RunParams::default().set("n", 256))
        .unwrap();
    assert_eq!(
        node(&r, "mid").params,
        json!({"n": 256, "f": 0.0, "mode": "plain", "nested": {"k": [256]}, "fixed": "x"})
    );
    // a missing param takes its default
    let d = recipe().resolve(&RunParams::default()).unwrap();
    assert_eq!(node(&d, "mid").params["n"], json!(600));
    assert!(node(&d, "mid").params["n"].is_i64() && node(&d, "mid").params["f"].is_f64());
}

#[test]
fn a_switched_off_node_is_bypassed() {
    let r = recipe()
        .resolve(&RunParams::default().set("on", false))
        .unwrap();
    assert!(r.nodes.iter().all(|n| n.id != "mid"));
    assert_eq!(node(&r, "last").inputs["alto"].from, "first.alto");
    let on = recipe().resolve(&RunParams::default()).unwrap();
    assert_eq!(node(&on, "last").inputs["alto"].from, "mid.alto");
    // a recipe output on the removed node follows too
    let mut y = recipe();
    y.outputs[0].wire = Some(Wire {
        from: "mid.alto".into(),
    });
    let r = y.resolve(&RunParams::default().set("on", false)).unwrap();
    assert_eq!(r.outputs[0].wire.as_ref().unwrap().from, "first.alto");
}

#[test]
fn every_validation_error() {
    let r = recipe();
    let err = |p: RunParams| r.resolve(&p).unwrap_err();
    assert_eq!(
        err(RunParams::default().set("nope", 1)),
        ParamError::Unknown("nope".into())
    );
    assert!(matches!(
        err(RunParams::default().set("on", "yes")),
        ParamError::WrongType { .. }
    ));
    assert!(matches!(
        err(RunParams::default().set("n", 1.5)),
        ParamError::WrongType { .. }
    ));
    assert!(matches!(
        err(RunParams::default().set("n", "7")),
        ParamError::WrongType { .. }
    ));
    assert!(matches!(
        err(RunParams::default().set("f", true)),
        ParamError::WrongType { .. }
    ));
    assert!(matches!(
        err(RunParams::default().set("mode", 3)),
        ParamError::WrongType { .. }
    ));
    assert!(matches!(
        err(RunParams::default().set("n", 0)),
        ParamError::OutOfRange { .. }
    ));
    assert!(matches!(
        err(RunParams::default().set("n", 1001)),
        ParamError::OutOfRange { .. }
    ));
    assert!(matches!(
        err(RunParams::default().set("f", 1.5)),
        ParamError::OutOfRange { .. }
    ));
    assert!(matches!(
        err(RunParams::default().set("mode", "wild")),
        ParamError::NotInValues { .. }
    ));
}

#[test]
fn declaration_and_use_errors() {
    let bad_default = R.replace("default: 600", "default: 5000");
    assert!(matches!(
        Recipe::from_yaml(&bad_default)
            .unwrap()
            .resolve(&RunParams::default()),
        Err(ParamError::BadDecl { .. })
    ));
    let no_values = R.replace("values: [plain, fancy], ", "");
    assert!(matches!(
        Recipe::from_yaml(&no_values)
            .unwrap()
            .resolve(&RunParams::default()),
        Err(ParamError::BadDecl { .. })
    ));
    let undeclared = R.replace("n: \"${params.n}\",", "n: \"${params.zzz}\",");
    assert!(matches!(
        Recipe::from_yaml(&undeclared)
            .unwrap()
            .resolve(&RunParams::default()),
        Err(ParamError::Undeclared { .. })
    ));
    let partial = R.replace("fixed: x", "fixed: \"pre-${params.n}\"");
    assert!(matches!(
        Recipe::from_yaml(&partial)
            .unwrap()
            .resolve(&RunParams::default()),
        Err(ParamError::NotWhole { .. })
    ));
    let bad_when = R.replace("when: ${params.on}", "when: ${params.n}");
    assert!(matches!(
        Recipe::from_yaml(&bad_when)
            .unwrap()
            .resolve(&RunParams::default()),
        Err(ParamError::BadWhen { .. })
    ));
    // a node with no same-named input cannot be switched off
    let mut r = recipe();
    let mid = r.nodes.iter_mut().find(|n| n.id == "mid").unwrap();
    mid.outputs = [("other".to_string(), PortType::Alto)].into();
    let last = r.nodes.iter_mut().find(|n| n.id == "last").unwrap();
    last.inputs.insert(
        "alto".into(),
        Wire {
            from: "mid.other".into(),
        },
    );
    let off = RunParams::default().set("on", false);
    assert!(matches!(r.resolve(&off), Err(ParamError::NoBypass { .. })));
}

#[test]
fn cli_pairs_are_read_as_the_declared_type() {
    let r = recipe();
    let pairs = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let p =
        RunParams::from_pairs(&r, &pairs(&["n=256", "on=false", "f=0.25", "mode=fancy"])).unwrap();
    assert_eq!(p.0["n"], json!(256));
    assert_eq!(p.0["on"], json!(false));
    assert_eq!(p.0["f"], json!(0.25));
    assert_eq!(p.0["mode"], json!("fancy"));
    assert!(matches!(
        RunParams::from_pairs(&r, &pairs(&["n"])),
        Err(ParamError::BadPair(_))
    ));
    assert!(matches!(
        RunParams::from_pairs(&r, &pairs(&["zz=1"])),
        Err(ParamError::Unknown(_))
    ));
    assert!(matches!(
        RunParams::from_pairs(&r, &pairs(&["n=abc"])),
        Err(ParamError::WrongType { .. })
    ));
    assert!(matches!(
        RunParams::from_pairs(&r, &pairs(&["on=1"])),
        Err(ParamError::WrongType { .. })
    ));
    assert!(matches!(
        RunParams::from_pairs(&r, &pairs(&["f=x"])),
        Err(ParamError::WrongType { .. })
    ));
    // range is checked at resolve, after parsing
    let p = RunParams::from_pairs(&r, &pairs(&["n=0"])).unwrap();
    assert!(matches!(r.resolve(&p), Err(ParamError::OutOfRange { .. })));
}

#[test]
fn chained_switched_off_nodes_follow_through() {
    // first -> a -> b -> last, with a and b both optional
    let y = r#"
name: chain
version: 1
meter: page
params:
  - {name: a, type: bool, default: true}
  - {name: b, type: bool, default: true}
inputs:
  - {name: page, type: image}
outputs:
  - {name: alto, type: alto, wire: b.alto}
nodes:
  - {id: first, name: t, inputs: {image: input.page}, outputs: {alto: alto}}
  - {id: a, name: t, when: "${params.a}", inputs: {alto: first.alto}, outputs: {alto: alto}}
  - {id: b, name: t, when: "${params.b}", inputs: {alto: a.alto}, outputs: {alto: alto}}
  - {id: last, name: t, inputs: {alto: b.alto}, outputs: {alto: alto}}
"#;
    let r = Recipe::from_yaml(y).unwrap();
    let both = r
        .resolve(&RunParams::default().set("a", false).set("b", false))
        .unwrap();
    assert_eq!(both.nodes.len(), 2);
    assert_eq!(node(&both, "last").inputs["alto"].from, "first.alto");
    assert_eq!(both.outputs[0].wire.as_ref().unwrap().from, "first.alto");
    let only_b = r.resolve(&RunParams::default().set("b", false)).unwrap();
    assert_eq!(node(&only_b, "last").inputs["alto"].from, "a.alto");
}

#[test]
fn when_takes_a_list_and_an_equality() {
    let y = |when: &str| {
        format!(
            r#"
name: w
version: 1
meter: page
params:
  - {{name: on, type: bool, default: true}}
  - {{name: mode, type: enum, default: a, values: [a, b]}}
inputs:
  - {{name: page, type: image}}
outputs:
  - {{name: alto, type: alto, wire: x.alto}}
nodes:
  - {{id: first, name: t, inputs: {{image: input.page}}, outputs: {{alto: alto}}}}
  - {{id: x, name: t, when: {when}, inputs: {{alto: first.alto}}, outputs: {{alto: alto}}}}
"#
        )
    };
    let has_x = |when: &str, run: RunParams| {
        let r = Recipe::from_yaml(&y(when)).unwrap().resolve(&run).unwrap();
        r.nodes.iter().any(|n| n.id == "x")
    };
    let both = r#"['${params.on}', {eq: ['${params.mode}', b]}]"#;
    assert!(!has_x(both, RunParams::default()));
    assert!(has_x(both, RunParams::default().set("mode", "b")));
    assert!(!has_x(
        both,
        RunParams::default().set("mode", "b").set("on", false)
    ));
    let ne = r#"{ne: ['${params.mode}', a]}"#;
    assert!(!has_x(ne, RunParams::default()));
    assert!(has_x(ne, RunParams::default().set("mode", "b")));
    let bad = Recipe::from_yaml(&y("{eq: [1]}"))
        .unwrap()
        .resolve(&RunParams::default());
    assert!(matches!(bad, Err(ParamError::BadWhen { .. })));
}

#[test]
fn a_header_condition_resolves_to_true_or_false() {
    let r = Recipe::from_yaml(&R.replace(
        "  - {id: last,",
        "  - {id: svc, service: s, path: /p, headers_when: {X-On: {ne: [\"${params.mode}\", plain]}}, inputs: {image: input.page}, outputs: {alto: alto}}\n  - {id: last,",
    ))
    .unwrap();
    let hdr = |m: &str| {
        let r = r.resolve(&RunParams::default().set("mode", m)).unwrap();
        node(&r, "svc").headers["X-On"].clone()
    };
    assert_eq!(
        (hdr("plain"), hdr("fancy")),
        ("false".into(), "true".into())
    );
}

#[test]
fn an_if_then_header_is_sent_only_when_its_condition_holds() {
    let r = Recipe::from_yaml(&R.replace(
        "  - {id: last,",
        "  - {id: svc, service: s, path: /p, headers_when: {X-K: {if: {any: [{eq: [\"${params.mode}\", fancy]}, false]}, then: \"8\"}}, inputs: {image: input.page}, outputs: {alto: alto}}\n  - {id: last,",
    ))
    .unwrap();
    let hdr = |m: &str| {
        let r = r.resolve(&RunParams::default().set("mode", m)).unwrap();
        node(&r, "svc").headers.get("X-K").cloned()
    };
    assert_eq!((hdr("plain"), hdr("fancy")), (None, Some("8".into())));
}

#[test]
fn a_header_set_twice_is_an_error() {
    let r = Recipe::from_yaml(&R.replace(
        "  - {id: last,",
        "  - {id: svc, service: s, path: /p, headers: {X-On: \"true\"}, headers_when: {X-On: true}, inputs: {image: input.page}, outputs: {alto: alto}}\n  - {id: last,",
    ))
    .unwrap();
    assert!(matches!(
        r.resolve(&RunParams::default()),
        Err(ParamError::HeaderTwice { .. })
    ));
}

const JR: &str = r#"
name: jdemo
version: 1
meter: page
params:
  - name: tpl
    type: json
    default: null
    doc: "a column template"
    schema:
      type: object
      additionalProperties:
        type: object
        required: [k]
        properties: {k: {type: integer}, seps: {type: array, items: {type: number}}}
inputs:
  - {name: page, type: image}
outputs:
  - {name: alto, type: alto, wire: t.alto}
nodes:
  - {id: t, name: t, params: {tpl: "${params.tpl}"}, inputs: {image: input.page}, outputs: {alto: alto}}
"#;

fn jr() -> Recipe {
    Recipe::from_yaml(JR).unwrap()
}

#[test]
fn a_json_param_reaches_the_node_whole() {
    let tpl = json!({"book1": {"k": 3, "seps": [0.3, 0.6]}});
    let r = jr()
        .resolve(&RunParams::default().set("tpl", tpl.clone()))
        .unwrap();
    assert_eq!(node(&r, "t").params["tpl"], tpl);
    let d = jr().resolve(&RunParams::default()).unwrap();
    assert_eq!(node(&d, "t").params["tpl"], json!(null));
}

#[test]
fn a_schema_violation_names_the_param_and_the_path() {
    let bad = json!({"book1": {"k": "three"}});
    let e = jr()
        .resolve(&RunParams::default().set("tpl", bad))
        .unwrap_err()
        .to_string();
    assert!(e.contains("`tpl`") && e.contains("/book1/k"), "{e}");
}

#[test]
fn json_pairs_take_inline_json_or_a_file() {
    let r = jr();
    let one = |v: &str| RunParams::from_pairs(&r, &[format!("tpl={v}")]);
    assert_eq!(
        one(r#"{"b":{"k":2}}"#).unwrap().0["tpl"],
        json!({"b": {"k": 2}})
    );
    let f = std::env::temp_dir().join("archaic_recipes_tpl_test.json");
    std::fs::write(&f, r#"{"c": {"k": 5}}"#).unwrap();
    assert_eq!(
        one(&format!("@{}", f.display())).unwrap().0["tpl"],
        json!({"c": {"k": 5}})
    );
    assert!(one("{nope").is_err());
    assert!(one("@/no/such/file.json").is_err());
}

#[test]
fn json_declaration_errors() {
    let bad_default = JR.replace("default: null", "default: {b: {k: x}}");
    assert!(matches!(
        Recipe::from_yaml(&bad_default)
            .unwrap()
            .resolve(&RunParams::default()),
        Err(ParamError::BadDecl { .. })
    ));
    let bad_schema = JR.replace(
        "type: object\n      additionalProperties",
        "type: 7\n      additionalProperties",
    );
    assert!(matches!(
        Recipe::from_yaml(&bad_schema)
            .unwrap()
            .resolve(&RunParams::default()),
        Err(ParamError::BadDecl { .. })
    ));
    let scalar_default = JR.replace("default: null", "default: 3");
    assert!(matches!(
        Recipe::from_yaml(&scalar_default)
            .unwrap()
            .resolve(&RunParams::default()),
        Err(ParamError::BadDecl { .. })
    ));
}

#[test]
fn the_listing_carries_type_and_schema() {
    let r = jr();
    let d = serde_json::to_value(&r.params()[0]).unwrap();
    assert_eq!(d["type"], "json");
    assert_eq!(d["schema"]["type"], "object");
    // other types list no schema
    assert!(
        serde_json::to_value(&recipe().params()[1])
            .unwrap()
            .get("schema")
            .is_none()
    );
}

/// An editor shows all of them at once; a run stops at the first, as ever.
#[test]
fn everything_the_defaults_break_is_told_at_once() {
    let r = Recipe::from_yaml(
        "name: t
version: 1
meter: page
params:
  - {name: size, type: int, default: 9, max: 5}
  - {name: how, type: enum, default: a}
  - {name: on, type: bool, default: true}
inputs: [{name: image, type: image}]
nodes:
  - {id: a, name: x, params: {p: '${params.gone}', q: ['${params.lost}', 'x${params.on}']}, inputs: {image: input.image}, outputs: {o: image}}
  - {id: b, name: x, when: '${params.reread}', inputs: {image: a.o}, outputs: {image: image}}
  - {id: c, name: x, when: 3, inputs: {image: b.image}, outputs: {image: image}}
  - {id: d, name: x, when: false, inputs: {image: c.image}, outputs: {other: image}}
  - {id: e, name: x, inputs: {image: d.other}, outputs: {image: image}}
  - {id: f, name: x, headers_when: {X-A: '${params.none}'}, inputs: {image: d.other}, outputs: {image: image}}
",
    )
    .unwrap();
    let all = r.resolve_all(&RunParams::default()).unwrap_err();
    let shown: Vec<String> = all.iter().map(|e| e.to_string()).collect();
    let has = |what: &str| {
        assert_eq!(
            shown.iter().filter(|s| s.contains(what)).count(),
            1,
            "{what}: {shown:#?}"
        )
    };
    for what in [
        "`size`",
        "`how`",
        "params.gone",
        "params.lost",
        "`x${params.on}`",
        "params.reread",
        "`c`",
        "`d`",
        "params.none",
    ] {
        has(what);
    }
    assert_eq!(shown.len(), 9, "{shown:#?}");
    // the first of them is what a run says
    assert_eq!(r.resolve(&RunParams::default()).unwrap_err(), all[0]);
}

/// The value a condition sends can itself be a parameter: a run sent `${params.reader}` as it stands once.
#[test]
fn a_value_that_a_condition_sends_is_filled_in() {
    let r = Recipe::from_yaml(
        "name: t
version: 1
meter: page
params: [{name: reader, type: enum, default: base, values: [base, old]}]
nodes:
  - {id: a, name: x, headers_when: {X-Reader: {if: {ne: ['${params.reader}', base]}, then: '${params.reader}'}, X-On: {eq: ['${params.reader}', old]}}}
",
    )
    .unwrap();
    let headers = |reader: &str| {
        let run = RunParams::default().set("reader", reader);
        r.resolve(&run).unwrap().nodes[0].headers.clone()
    };
    let of = |all: &[(&str, &str)]| -> std::collections::BTreeMap<String, String> {
        all.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    assert_eq!(headers("base"), of(&[("X-On", "false")]));
    assert_eq!(headers("old"), of(&[("X-On", "true"), ("X-Reader", "old")]));
}

/// References that double at each level: 1 KB of text took the checker 9 s, and three levels more eight times that.
#[test]
fn a_parameters_schema_has_no_references_and_a_limit() {
    let with = |schema: serde_json::Value| {
        let text = format!(
            "name: t\nversion: 1\nmeter: page\nnodes: []\nparams: [{{name: p, type: json, default: {{}}, schema: {schema}}}]\n"
        );
        let start = std::time::Instant::now();
        let end = Recipe::from_yaml(&text)
            .unwrap()
            .resolve(&RunParams::default());
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
        end.map(|_| ()).map_err(|e| e.to_string())
    };
    let mut defs = serde_json::Map::new();
    for i in 0..60 {
        let next = json!({"$ref": format!("#/$defs/l{}", i + 1)});
        defs.insert(format!("l{i}"), json!({"allOf": [next, next]}));
    }
    defs.insert("l60".into(), json!({"type": "object"}));
    let doubling = json!({"$defs": defs, "$ref": "#/$defs/l0"});
    for (schema, why) in [
        (doubling, "$ref"),
        (
            json!({"items": {"not": {"pattern": "(a|a)*$"}}}),
            "`pattern`",
        ),
        (json!({"patternProperties": {"a": {}}}), "patternProperties"),
        (json!({"properties": {"a": {"format": "regex"}}}), "format"),
        (
            json!({"properties": {"a": {"$dynamicRef": "#x"}}}),
            "$dynamicRef",
        ),
        (
            (0..40).fold(json!({}), |s, _| json!({"allOf": [s]})),
            "deep",
        ),
        (json!({"enum": (0..20_000).collect::<Vec<_>>()}), "large"),
    ] {
        let e = with(schema).unwrap_err();
        assert!(e.contains("`p`") && e.contains(why), "{why}: {e}");
    }
    // the same words where they are no keywords
    let names = json!({"properties": {"pattern": {"type": "string"}, "$ref": {"const": {"pattern": "a"}}}, "default": {"$ref": 1}});
    assert_eq!(with(names), Ok(()));
    assert_eq!(
        with(
            json!({"type": "object", "properties": {"a": {"anyOf": [{"type": "string"}, {"type": "null"}]}}})
        ),
        Ok(())
    );
}

const PICK: &str = r#"
name: pick
version: 1
meter: page
params:
  - {name: model, type: enum, default: "mlflow:split-a@1", values_from: {models_for: splitter}, doc: "the model"}
inputs:
  - {name: page, type: tsdo}
outputs:
  - {name: page, type: tsdo, wire: s.page}
models:
  chosen: {service: splitter, model: "${params.model}", version: "${params.v}"}
nodes:
  - {id: s, service: splitter, model: chosen, inputs: {page: input.page}, outputs: {page: tsdo}}
"#;

#[test]
fn a_choice_from_the_catalogue_takes_any_well_formed_value_and_goes_into_the_models() {
    let y = PICK.replace(", version: \"${params.v}\"", "");
    let r = Recipe::from_yaml(&y).unwrap();
    let d = r.resolve(&RunParams::default()).unwrap();
    assert_eq!(d.models["chosen"].model, "mlflow:split-a@1");
    let r2 = r
        .resolve(&RunParams::default().set("model", "mlflow:other@12"))
        .unwrap();
    assert_eq!(r2.models["chosen"].model, "mlflow:other@12");
    // the node that names it keeps its key
    assert_eq!(node(&r2, "s").model.as_deref(), Some("chosen"));
    for bad in ["", "two words", "a\nb"] {
        let e = r
            .resolve(&RunParams::default().set("model", bad))
            .unwrap_err();
        assert!(matches!(e, ParamError::WrongType { .. }), "{bad:?}: {e}");
    }
    let e = r
        .resolve(&RunParams::default().set("model", 7))
        .unwrap_err();
    assert!(matches!(e, ParamError::WrongType { .. }), "{e}");
}

#[test]
fn a_choice_from_the_catalogue_lists_nothing_by_itself_and_names_a_service() {
    let r = Recipe::from_yaml(&PICK.replace(", version: \"${params.v}\"", "")).unwrap();
    assert_eq!(
        r.params()[0].values_from.as_ref().unwrap().models_for,
        "splitter"
    );
    // written values and a choice from the catalogue are two ways of saying one thing
    let both = PICK.replace("values_from:", "values: [a], values_from:");
    let e = Recipe::from_yaml(&both)
        .unwrap()
        .resolve(&RunParams::default())
        .unwrap_err();
    assert!(matches!(e, ParamError::BadDecl { .. }), "{e}");
    // only an enum has one
    let int = PICK.replace(
        "type: enum, default: \"mlflow:split-a@1\"",
        "type: int, default: 1",
    );
    let e = Recipe::from_yaml(&int)
        .unwrap()
        .resolve(&RunParams::default())
        .unwrap_err();
    assert!(matches!(e, ParamError::BadDecl { .. }), "{e}");
    // a recipe without it reads and writes as before
    assert!(
        !serde_json::to_string(&recipe().params()[3])
            .unwrap()
            .contains("values_from")
    );
}

#[test]
fn a_models_entry_may_follow_a_parameter_but_only_a_declared_one() {
    let r = Recipe::from_yaml(PICK).unwrap();
    let e = r.resolve(&RunParams::default()).unwrap_err();
    assert!(
        matches!(e, ParamError::Undeclared { ref name, .. } if name == "v"),
        "{e}"
    );
}

#[test]
fn a_choice_can_be_limited_to_one_task_of_a_service() {
    let y = PICK.replace(
        "models_for: splitter}",
        "models_for: splitter, task: lines}",
    );
    let r = Recipe::from_yaml(&y.replace(", version: \"${params.v}\"", "")).unwrap();
    let from = r.params()[0].values_from.as_ref().unwrap();
    assert_eq!(
        (from.models_for.as_str(), from.task.as_deref()),
        ("splitter", Some("lines"))
    );
    // nothing else is allowed in it
    let odd = PICK.replace("models_for: splitter}", "models_for: splitter, color: red}");
    assert!(Recipe::from_yaml(&odd).is_err());
}

/// What a recipe of a public pack says: no model is named, and nobody has chosen yet.
fn unchosen() -> Recipe {
    let y = PICK
        .replace(", version: \"${params.v}\"", "")
        .replace("default: \"mlflow:split-a@1\"", "default: null");
    Recipe::from_yaml(&y).unwrap()
}

#[test]
fn a_recipe_with_no_choice_yet_resolves_and_says_which_parameter_waits() {
    let r = unchosen();
    let d = r.resolve(&RunParams::default()).unwrap();
    assert_eq!(d.not_chosen(), ["model"]);
    // the placeholder stays where the model would be, so that nobody takes it for a name
    assert_eq!(d.models["chosen"].model, "${params.model}");
    // a choice settles it, and so does null given again
    let c = r
        .resolve(&RunParams::default().set("model", "mlflow:x@2"))
        .unwrap();
    assert!(c.not_chosen().is_empty());
    assert_eq!(c.models["chosen"].model, "mlflow:x@2");
    let again = r
        .resolve(&RunParams::default().set("model", serde_json::Value::Null))
        .unwrap();
    assert_eq!(again.not_chosen(), ["model"]);
    // a mistake is still an error, and null is for a choice from the catalogue alone
    assert!(
        r.resolve(&RunParams::default().set("model", "two words"))
            .is_err()
    );
    let plain = recipe_with_null_enum();
    assert!(plain.resolve(&RunParams::default()).is_err());
    // a model that no step names waits for nobody
    let unused = Recipe::from_yaml(
        &PICK
            .replace("model: chosen, ", "")
            .replace("default: \"mlflow:split-a@1\"", "default: null")
            .replace(", version: \"${params.v}\"", ""),
    )
    .unwrap();
    assert!(
        unused
            .resolve(&RunParams::default())
            .unwrap()
            .not_chosen()
            .is_empty()
    );
}

fn recipe_with_null_enum() -> Recipe {
    Recipe::from_yaml(&R.replace(
        "default: plain, values: [plain, fancy]",
        "default: null, values: [plain, fancy]",
    ))
    .unwrap()
}
