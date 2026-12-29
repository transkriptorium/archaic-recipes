use archaic_recipes_core::*;

fn cat() -> Catalogue {
    let mut c = Catalogue::default();
    c.services.insert(
        "layout".into(),
        ServiceSig {
            inputs: [("image".to_string(), PortType::Image)].into(),
            outputs: [("layout".to_string(), PortType::Layout)].into(),
        },
    );
    c.transforms.insert(
        "test.merge".into(),
        TransformSig {
            inputs: [("layout".to_string(), PortType::Layout)].into(),
            outputs: [("alto".to_string(), PortType::Alto)].into(),
        },
    );
    c
}

const OK: &str = r#"
name: demo
version: 1
meter: page
inputs:
  - {name: page, type: image}
outputs:
  - {name: alto, type: alto, wire: merge.alto}
nodes:
  - id: merge
    name: test.merge
    inputs: {layout: lay.layout}
    outputs: {alto: alto}
  - id: lay
    service: layout
    path: /layout
    inputs: {image: input.page}
    outputs: {layout: layout}
"#;

fn errs(y: &str) -> Vec<CheckError> {
    check(&Recipe::from_yaml(y).unwrap(), &cat()).unwrap_err()
}

#[test]
fn parses_minimal_recipe() {
    let r = Recipe::from_yaml(OK).unwrap();
    assert_eq!(r.nodes.len(), 2);
    assert_eq!(r.nodes[0].concurrency, 1);
    assert_eq!(r.nodes[0].retries, 0);
}

#[test]
fn topological_order() {
    let p = check(&Recipe::from_yaml(OK).unwrap(), &cat()).unwrap();
    let ids: Vec<_> = p.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["lay", "merge"]);
}

#[test]
fn rejects_type_mismatch() {
    let y = OK.replace("{layout: lay.layout}", "{layout: other.alto}").replace(
        "nodes:",
        "nodes:\n  - {id: other, name: test.merge, inputs: {layout: lay.layout}, outputs: {alto: alto}}",
    );
    assert!(errs(&y).contains(&CheckError::TypeMismatch {
        node: "merge".into(),
        port: "layout".into(),
        expected: PortType::Layout,
        found: PortType::Alto
    }));
}

#[test]
fn rejects_cycle() {
    let y = OK.replace("input.page", "merge.alto").replace(
        "outputs: {layout: layout}",
        "outputs: {layout: layout, alto: alto}",
    );
    assert!(errs(&y).contains(&CheckError::Cycle));
}

#[test]
fn rejects_unknown_service() {
    assert!(
        errs(&OK.replace("service: layout", "service: nope"))
            .contains(&CheckError::UnknownService("nope".into()))
    );
}

#[test]
fn rejects_unwired_input() {
    assert!(
        errs(&OK.replace("inputs: {image: input.page}", "inputs: {}")).contains(
            &CheckError::UnwiredInput {
                node: "lay".into(),
                port: "image".into()
            }
        )
    );
}

#[test]
fn rejects_dangling_wire() {
    assert!(
        errs(&OK.replace("lay.layout", "ghost.layout")).contains(&CheckError::DanglingWire {
            node: "merge".into(),
            wire: "ghost.layout".into()
        })
    );
}

#[test]
fn rejects_duplicate_node_id() {
    assert!(
        errs(&OK.replace("id: merge", "id: lay"))
            .contains(&CheckError::DuplicateNode("lay".into()))
    );
}

fn port_err(from: &str, to: &str, node: &str, port: &str) -> bool {
    errs(&OK.replace(from, to)).contains(&CheckError::UnknownPort {
        node: node.into(),
        port: port.into(),
    })
}

#[test]
fn rejects_wrong_declared_output_type() {
    assert!(
        errs(&OK.replace("outputs: {layout: layout}", "outputs: {layout: image}")).contains(
            &CheckError::TypeMismatch {
                node: "lay".into(),
                port: "layout".into(),
                expected: PortType::Layout,
                found: PortType::Image
            }
        )
    );
}

#[test]
fn rejects_unknown_input_port() {
    assert!(port_err(
        "{image: input.page}",
        "{image: input.page, extra: input.page}",
        "lay",
        "extra"
    ));
}

#[test]
fn rejects_unknown_output_port() {
    assert!(port_err(
        "outputs: {layout: layout}",
        "outputs: {layout: layout, bogus: text}",
        "lay",
        "bogus"
    ));
}

fn text_cat() -> Catalogue {
    let mut c = Catalogue::default();
    let t = |ins: &[&str]| ServiceSig {
        inputs: ins
            .iter()
            .map(|i| (i.to_string(), PortType::Text))
            .collect(),
        outputs: [("o".to_string(), PortType::Text)].into(),
    };
    c.transforms.insert("one".into(), t(&["x"]));
    c.transforms.insert("two".into(), t(&["x", "y"]));
    c
}

fn text_recipe(nodes: &str) -> Recipe {
    Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: i, type: text}}]\nnodes:\n{nodes}"
    ))
    .unwrap()
}

/// It stands in front of what the step says: `a: b` would make more of it.
#[test]
fn an_id_is_a_plain_word() {
    let of = |id: &str| {
        let r = text_recipe(&format!(
            "  - {{id: \"{id}\", name: one, inputs: {{x: input.t}}, outputs: {{o: text}}}}\n"
        ));
        let all = check(&r, &text_cat()).err().unwrap_or_default();
        let bad =
            |e: &&CheckError| matches!(e, CheckError::BadText { at, .. } if at.ends_with(", id"));
        all.iter().filter(bad).count()
    };
    for good in ["read", "layout-fix", "A_1"] {
        assert_eq!(of(good), 0, "{good}");
    }
    for bad in ["a: b", "a b", "a.b", "é", "a\\nb", ""] {
        assert_eq!(of(bad), 1, "{bad}");
    }
}

#[test]
fn rejects_self_loop() {
    let r = text_recipe("  - {id: a, name: one, inputs: {x: a.o}, outputs: {o: text}}\n");
    assert!(
        check(&r, &text_cat())
            .unwrap_err()
            .contains(&CheckError::Cycle)
    );
}

#[test]
fn diamond_order() {
    let r = text_recipe(
        "  - {id: d, name: two, inputs: {x: b.o, y: c.o}, outputs: {o: text}}\n\
         \x20 - {id: c, name: one, inputs: {x: a.o}, outputs: {o: text}}\n\
         \x20 - {id: b, name: one, inputs: {x: a.o}, outputs: {o: text}}\n\
         \x20 - {id: a, name: one, inputs: {x: input.i}, outputs: {o: text}}\n",
    );
    let ids: Vec<_> = check(&r, &text_cat())
        .unwrap()
        .nodes
        .into_iter()
        .map(|n| n.id)
        .collect();
    assert_eq!(ids, ["a", "b", "c", "d"]);
}

fn model_cat() -> Catalogue {
    let mut c = text_cat();
    c.model_transforms.insert("one".into());
    c
}

const MODEL_NODE: &str = "  - {id: a, name: one, inputs: {x: input.i}, outputs: {o: text}}\n";

#[test]
fn rejects_a_model_transform_without_a_declared_model() {
    let r = text_recipe(MODEL_NODE);
    assert_eq!(
        check(&r, &model_cat()).unwrap_err(),
        [CheckError::UndeclaredModel("a".into())]
    );
}

#[test]
fn declared_model_passes_and_is_exposed() {
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: i, type: text}}]\n\
         models:\n  vllm: {{model: org/m, kind: openai-chat, min_context: 32768}}\nnodes:\n{MODEL_NODE}"
    ))
    .unwrap();
    let plan = check(&r, &model_cat()).unwrap();
    assert_eq!(plan.models["vllm"].model, "org/m");
    let q = &r.model_requirements()["vllm"];
    assert_eq!(
        (q.kind.as_deref(), q.min_context),
        (Some("openai-chat"), Some(32768))
    );
    // a recipe without models serializes without the key
    assert!(
        !serde_yaml::to_string(&text_recipe(MODEL_NODE))
            .unwrap()
            .contains("models")
    );
}

#[test]
fn service_requirements_takes_max_concurrency_per_service() {
    let r = Recipe::from_yaml(
        r#"
name: d
version: 1
meter: page
nodes:
  - {id: a, service: pero, path: /p, concurrency: 2}
  - {id: b, service: pero, path: /p, concurrency: 4}
  - {id: c, service: layout, path: /l}
"#,
    )
    .unwrap();
    let got: Vec<_> = r
        .service_requirements()
        .into_iter()
        .map(|(k, v)| (k, v.concurrency))
        .collect();
    assert_eq!(got, [("layout".to_string(), 1), ("pero".to_string(), 4)]);
}

#[test]
fn transform_nodes_are_not_services() {
    let r = Recipe::from_yaml(
        "name: d\nversion: 1\nmeter: page\nnodes:\n  - {id: m, name: test.merge}\n",
    )
    .unwrap();
    assert!(r.service_requirements().is_empty());
}

#[test]
fn an_optional_port_must_be_an_output_of_the_node() {
    let mut cat = Catalogue::default();
    cat.transforms.insert(
        "t".into(),
        ServiceSig {
            inputs: [("image".to_string(), PortType::Image)].into(),
            outputs: [("alto".to_string(), PortType::Alto)].into(),
        },
    );
    let y = |opt: &str| {
        format!(
            "name: t\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}]\nnodes:\n  - {{id: n, name: t, optional: [{opt}], inputs: {{image: input.image}}, outputs: {{alto: alto}}}}\n"
        )
    };
    assert!(check(&Recipe::from_yaml(&y("alto")).unwrap(), &cat).is_ok());
    let e = check(&Recipe::from_yaml(&y("alt")).unwrap(), &cat).unwrap_err();
    assert_eq!(
        e,
        [CheckError::UnknownPort {
            node: "n".into(),
            port: "alt".into()
        }]
    );
}

#[test]
fn alto_type_is_an_alias_of_doc() {
    let mut c = cat();
    c.transforms.get_mut("test.merge").unwrap().outputs =
        [("alto".to_string(), PortType::Doc)].into();
    let r = Recipe::from_yaml(OK).unwrap();
    assert!(check(&r, &c).is_ok());
    assert!(
        check(
            &Recipe::from_yaml(&OK.replace("type: alto", "type: doc")).unwrap(),
            &cat()
        )
        .is_ok()
    );
    // an old recipe still lists its port as `alto`; a new one as `doc`
    assert_eq!(serde_json::to_value(r.outputs[0].ty).unwrap(), "alto");
    assert_eq!(serde_json::to_value(PortType::Doc).unwrap(), "doc");
    assert_ne!(PortType::Doc, PortType::Text);
}

#[test]
fn pool_is_not_a_recipe_output() {
    let mut c = text_cat();
    c.transforms.insert(
        "split".into(),
        ServiceSig {
            inputs: [("x".to_string(), PortType::Text)].into(),
            outputs: [("o".to_string(), PortType::Pool)].into(),
        },
    );
    let r = Recipe::from_yaml(
        "name: t\nversion: 1\nmeter: page\ninputs: [{name: i, type: text}]\noutputs: [{name: p, type: pool, wire: s.o}]\nnodes:\n  - {id: s, name: split, inputs: {x: input.i}, outputs: {o: pool}}\n",
    )
    .unwrap();
    assert_eq!(
        check(&r, &c).unwrap_err(),
        [CheckError::NotAnOutput {
            output: "p".into(),
            why: "pool is an internal wire, not an output",
        }]
    );
}

/// `src` makes a pool from text; `unit` maps a pool to a pool.
fn pool_cat() -> Catalogue {
    let mut c = text_cat();
    let sig = |i: PortType| ServiceSig {
        inputs: [("page".to_string(), i)].into(),
        outputs: [("page".to_string(), PortType::Pool)].into(),
    };
    c.transforms.insert("src".into(), sig(PortType::Text));
    c.transforms.insert("unit".into(), sig(PortType::Pool));
    c
}

fn per_unit(node: &str, extra: &str) -> Result<Plan, Vec<CheckError>> {
    check(
        &text_recipe(&format!(
            "  - {{id: s, name: src, inputs: {{page: input.i}}, outputs: {{page: pool}}}}\n  - {{id: {node}, inputs: {{page: s.page}}, outputs: {{page: pool}}, {extra}}}\n"
        )),
        &pool_cat(),
    )
}

#[test]
fn each_node_needs_one_pool_port() {
    let p = per_unit("u", "name: unit, each: line, select: low").unwrap();
    let u = p.nodes.iter().find(|n| n.id == "u").unwrap();
    assert_eq!(
        (u.each, u.select.as_deref(), u.window),
        (Some(Each::Line), Some("low"), 0)
    );
    assert!(per_unit("u", "name: unit, each: region, select: table").is_ok());
    let bad = |e: Vec<CheckError>| {
        e.iter()
            .any(|e| matches!(e, CheckError::PerUnit { node, why } if node == "u" && why.contains("one input `page: pool`")))
    };
    // a text input, not a pool
    let r = text_recipe(
        "  - {id: u, name: src, each: line, inputs: {page: input.i}, outputs: {page: pool}}\n",
    );
    assert!(bad(check(&r, &pool_cat()).unwrap_err()));
    // a service is not a per-unit node
    let mut c = pool_cat();
    c.services
        .insert("svc".into(), c.transforms["unit"].clone());
    let r = text_recipe(
        "  - {id: s, name: src, inputs: {page: input.i}, outputs: {page: pool}}\n  - {id: u, service: svc, path: /, each: line, inputs: {page: s.page}, outputs: {page: pool}}\n",
    );
    assert!(bad(check(&r, &c).unwrap_err()));
    // `select` alone is refused
    assert_eq!(
        per_unit("u", "name: unit, select: low").unwrap_err(),
        [CheckError::PerUnit {
            node: "u".into(),
            why: "`select` needs `each`"
        }]
    );
}

#[test]
fn each_node_takes_other_inputs_beside_one_pool() {
    let mut c = pool_cat();
    c.transforms
        .get_mut("unit")
        .unwrap()
        .inputs
        .insert("image".into(), PortType::Image);
    let run = |inputs: &str| {
        let r = Recipe::from_yaml(&format!(
            "name: t\nversion: 1\nmeter: page\ninputs: [{{name: i, type: text}}, {{name: img, type: image}}]\nnodes:\n  - {{id: s, name: src, inputs: {{page: input.i}}, outputs: {{page: pool}}}}\n  - {{id: t, name: src, inputs: {{page: input.i}}, outputs: {{page: pool}}}}\n  - {{id: u, name: unit, each: line, inputs: {{{inputs}}}, outputs: {{page: pool}}}}\n"
        ))
        .unwrap();
        check(&r, &c)
    };
    assert!(run("page: s.page, image: input.img").is_ok());
    // no pool input
    assert!(
        run("image: input.img")
            .unwrap_err()
            .iter()
            .any(|e| matches!(e, CheckError::PerUnit { node, .. } if node == "u"))
    );
    // two pool inputs
    assert!(
        run("page: s.page, image: t.page")
            .unwrap_err()
            .iter()
            .any(|e| matches!(e, CheckError::PerUnit { node, .. } if node == "u"))
    );
}

#[test]
fn window_needs_each_line() {
    for extra in [
        "name: unit, window: 1",
        "name: unit, each: region, window: 1",
    ] {
        assert_eq!(
            per_unit("u", extra).unwrap_err(),
            [CheckError::PerUnit {
                node: "u".into(),
                why: "`window` needs `each: line`"
            }],
            "{extra}"
        );
    }
    assert!(per_unit("u", "name: unit, each: line, window: 0").is_ok());
    // a window over a pool no `each: line` node made has no neighbours to wait for
    assert_eq!(
        per_unit("u", "name: unit, each: line, window: 1").unwrap_err(),
        [CheckError::PerUnit {
            node: "u".into(),
            why: "`window` needs an input from an `each: line` node"
        }]
    );
    let r = text_recipe(
        "  - {id: s, name: src, inputs: {page: input.i}, outputs: {page: pool}}\n  - {id: a, name: unit, each: line, inputs: {page: s.page}, outputs: {page: pool}}\n  - {id: b, name: unit, each: line, window: 2, inputs: {page: a.page}, outputs: {page: pool}}\n",
    );
    let p = check(&r, &pool_cat()).unwrap();
    assert_eq!(p.nodes.iter().find(|n| n.id == "b").unwrap().window, 2);
}

#[test]
fn a_node_model_must_be_declared_and_replaces_vllm() {
    let y = |node: &str| {
        Recipe::from_yaml(&format!(
            "name: t\nversion: 1\nmeter: page\ninputs: [{{name: i, type: text}}]\n\
             models:\n  reader: {{model: org/reader}}\nnodes:\n{node}"
        ))
        .unwrap()
    };
    let named = |m: &str| {
        y(&format!(
            "  - {{id: a, name: one, model: {m}, inputs: {{x: input.i}}, outputs: {{o: text}}}}\n"
        ))
    };
    assert!(check(&named("reader"), &model_cat()).is_ok());
    assert_eq!(
        check(&named("ghost"), &model_cat()).unwrap_err(),
        [CheckError::UndeclaredModel("a".into())]
    );
    // no `model:` on the node means `vllm`, which this recipe lacks
    assert_eq!(
        check(&y(MODEL_NODE), &model_cat()).unwrap_err(),
        [CheckError::UndeclaredModel("a".into())]
    );
}

/// A recipe with `models:` as given and one step, `lay`, that calls the service `layout` with this `model:`.
fn with_model(models: &str, model: &str) -> Recipe {
    let y = OK
        .replace("nodes:\n", &format!("models:\n{models}nodes:\n"))
        .replace(
            "service: layout\n",
            &format!("service: layout\n    model: {model}\n"),
        );
    Recipe::from_yaml(&y).unwrap()
}

#[test]
fn a_service_step_names_its_model() {
    let r = with_model(
        "  blocks: {service: layout, source: mlflow, model: layout-det, version: 3}\n",
        "blocks",
    );
    let plan = check(&r, &cat()).unwrap();
    let m = &plan.models["blocks"];
    assert_eq!(
        (
            m.service.as_deref(),
            m.source.as_deref(),
            m.version.as_deref()
        ),
        (Some("layout"), Some("mlflow"), Some("3"))
    );
    // an alias is a text, and a number is one too
    for (written, read) in [("\"3\"", "3"), ("\"@inference\"", "@inference")] {
        let r = with_model(
            &format!("  blocks: {{service: layout, model: m, version: {written}}}\n"),
            "blocks",
        );
        assert_eq!(r.models["blocks"].version.as_deref(), Some(read));
    }
    // it asks for the model, and that names the service: the service without one is not asked for beside it
    assert!(r.service_requirements().is_empty());
    let json = serde_json::to_value(r.model_requirements()).unwrap();
    assert_eq!(
        json["blocks"],
        serde_json::json!({"model": "layout-det", "service": "layout", "source": "mlflow", "version": "3"})
    );
}

#[test]
fn a_model_of_another_service_is_refused() {
    let wrong = |node: &str, model: &str, why| CheckError::ModelService {
        node: node.into(),
        model: model.into(),
        why,
    };
    for models in ["  m: {service: pero, model: x}\n", "  m: {model: x}\n"] {
        assert_eq!(
            check(&with_model(models, "m"), &cat()).unwrap_err(),
            [wrong(
                "lay",
                "m",
                "the entry's `service` is not the one this step calls"
            )],
            "{models}"
        );
    }
    assert_eq!(
        check(
            &with_model("  m: {service: layout, model: x}\n", "ghost"),
            &cat()
        )
        .unwrap_err(),
        [CheckError::UndeclaredModel("lay".into())]
    );
    // a step that asks a model server cannot ask a service of another kind
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: i, type: text}}]\n\
         models:\n  vllm: {{service: lines, model: x}}\nnodes:\n{MODEL_NODE}"
    ))
    .unwrap();
    assert_eq!(
        check(&r, &model_cat()).unwrap_err(),
        [wrong(
            "a",
            "vllm",
            "this step asks a model server, `vllm`, and the entry's `service` is another"
        )]
    );
}

/// The entry's name is where its server is looked up: `pero` for a model of `lines` would call the PERO server.
#[test]
fn a_models_entry_may_not_have_the_name_of_another_service() {
    let mut both = cat();
    both.services
        .insert("pero".into(), both.services["layout"].clone());
    let refused = |r: &Recipe| check(r, &both).unwrap_err();
    assert_eq!(
        refused(&with_model("  pero: {service: layout, model: x}\n", "pero")),
        [CheckError::ModelName("pero".into())]
    );
    // no step names the entry, and still both it and a real `pero` step would claim the name
    let unused = "  m: {service: layout, model: x}\n  pero: {service: layout, model: y}\n";
    assert_eq!(
        refused(&with_model(unused, "m")),
        [CheckError::ModelName("pero".into())]
    );
    // its own service's name is fine: one model, and one server for it
    assert!(
        check(
            &with_model("  layout: {service: layout, model: x}\n", "layout"),
            &cat()
        )
        .is_ok()
    );
    // and a model server's entry called like a service is as wrong
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: i, type: text}}]\n\
         models:\n  pero: {{model: x}}\nnodes:\n{}",
        MODEL_NODE.replace("name: one", "name: one, model: pero")
    ))
    .unwrap();
    let mut c = model_cat();
    c.services = both.services.clone();
    assert_eq!(
        check(&r, &c).unwrap_err(),
        [CheckError::ModelName("pero".into())]
    );
}

#[test]
fn an_empty_version_is_refused() {
    for v in ["\"\"", "\" \"", "\"@\""] {
        let y = OK.replace(
            "nodes:\n",
            &format!("models:\n  m: {{service: layout, model: x, version: {v}}}\nnodes:\n"),
        );
        let e = Recipe::from_yaml(&y).unwrap_err().to_string();
        assert!(e.contains("version"), "{v}: {e}");
    }
}

#[test]
fn a_transform_node_lists_the_services_it_uses() {
    let r = Recipe::from_yaml(
        "name: d\nversion: 1\nmeter: page\nnodes:\n  - {id: m, name: test.seg, concurrency: 3, uses: [segmenter]}\n  - {id: s, service: segmenter, concurrency: 2}\n",
    )
    .unwrap();
    let got: Vec<_> = r
        .service_requirements()
        .into_iter()
        .map(|(k, v)| (k, v.concurrency))
        .collect();
    assert_eq!(got, [("segmenter".to_string(), 3)]);
}

#[test]
fn uses_must_name_a_declared_contract_service() {
    let mut c = cat();
    let seg: Contract = serde_yaml::from_str(
        "{path: /page, request: image, inputs: {image: image}, outputs: {lines: json}}",
    )
    .unwrap();
    c.contracts.insert("seg".into(), seg);
    let with = |uses: &str| {
        OK.replace(
            "name: test.merge",
            &format!("name: test.merge\n    uses: [{uses}]"),
        )
    };
    assert!(check(&Recipe::from_yaml(&with("seg")).unwrap(), &c).is_ok());
    // `layout` is the engine's own service, `nope` is nothing
    let errs = check(&Recipe::from_yaml(&with("layout, nope")).unwrap(), &c).unwrap_err();
    let bad = |s: &str| CheckError::UnknownUses {
        node: "merge".into(),
        service: s.into(),
    };
    assert_eq!(errs, [bad("nope")]);
}

/// Recorded before ports could carry many: hosts identify a recipe by the hash of this text.
#[test]
fn printed_recipe_serialises_as_before() {
    let r = Recipe::from_yaml(include_str!("../../../examples/pero-basic/recipe.yaml")).unwrap();
    assert_eq!(
        serde_json::to_string(&r).unwrap(),
        r#"{"name":"pero-basic","version":1,"standalone":true,"meter":"page","inputs":[{"name":"pages","type":"image","wire":null}],"outputs":[{"name":"alto","type":"alto","wire":"doc.alto"},{"name":"source","type":"pero_result","wire":"pero.pero"}],"nodes":[{"id":"pero","service":"pero","path":"/page","inputs":{"image":"input.pages"},"outputs":{"pero":"pero_result"},"concurrency":2,"retries":2,"timeout_secs":null,"params":null},{"id":"doc","name":"pero.to_doc","inputs":{"pero":"pero.pero"},"outputs":{"alto":"alto"},"concurrency":1,"retries":0,"timeout_secs":null,"params":null}]}"#
    );
}

/// `cut` makes many images of a page and its document; `pair` has a second output, `texts` makes many texts, `see` reads one image.
fn many_cat() -> Catalogue {
    use PortType::{Image, Text, Tsdo};
    let mut c = Catalogue::default();
    for (name, outs) in [
        ("cut", vec![("tiles", Image)]),
        ("pair", vec![("tiles", Image), ("note", Text)]),
        ("texts", vec![("tiles", Text)]),
        ("see", vec![("o", Image)]),
    ] {
        let ins = [("image", Image), ("page", Tsdo)];
        let own = |p: &[(&str, PortType)]| p.iter().map(|(n, t)| (n.to_string(), *t)).collect();
        c.transforms.insert(
            name.into(),
            ServiceSig {
                inputs: own(if name == "see" { &ins[..1] } else { &ins }),
                outputs: own(&outs),
            },
        );
        if name != "see" {
            c.many.insert(name.into(), ["tiles".to_string()].into());
        }
    }
    // as a derived schema looks: a dialect, a format no validator knows, a closed object
    c.options.insert(
        "cut".into(),
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "flatten": {"type": "boolean", "default": false},
                "pad": {"type": "integer", "format": "uint32", "minimum": 0}
            },
            "additionalProperties": false
        }),
    );
    c
}

const CUT: &str = "  - {id: a, name: cut, inputs: {image: input.image, page: input.page}, outputs: {tiles: image}}\n";
const TILES: &str = "{name: tiles, type: files, wire: a.tiles}";

fn many_check(outputs: &str, nodes: &str) -> Result<Plan, Vec<CheckError>> {
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}, {{name: page, type: tsdo}}]\noutputs: [{outputs}]\nnodes:\n{nodes}"
    ))
    .unwrap();
    check(&r, &many_cat())
}

fn many_err(node: &str, port: &str, why: &'static str) -> CheckError {
    CheckError::Many {
        node: node.into(),
        port: port.into(),
        why,
    }
}

#[test]
fn many_images_go_to_a_files_output() {
    let plan = many_check(TILES, CUT).unwrap();
    assert_eq!(plan.outputs[0].ty, PortType::Files);
    assert_eq!(serde_json::to_value(PortType::Files).unwrap(), "files");
    assert_eq!(serde_json::to_value(PortType::Tsdo).unwrap(), "tsdo");
    assert_ne!(PortType::Tsdo, PortType::Doc);
}

#[test]
fn a_files_output_needs_many_images() {
    let why = "a `files` output takes a wire of many `image`";
    // one image
    assert_eq!(
        many_check(
            "{name: tiles, type: files, wire: s.o}",
            "  - {id: s, name: see, inputs: {image: input.image}, outputs: {o: image}}\n"
        )
        .unwrap_err(),
        [many_err("output", "tiles", why)]
    );
    // many texts
    assert_eq!(
        many_check(
            TILES,
            &CUT.replace("name: cut", "name: texts")
                .replace("tiles: image", "tiles: text")
        )
        .unwrap_err(),
        [many_err("output", "tiles", why)]
    );
}

#[test]
fn a_many_wire_goes_nowhere_but_a_files_output() {
    let why = "this wire or port carries many values; only a recipe output of type `files` takes them yet";
    let see = "  - {id: s, name: see, inputs: {image: a.tiles}, outputs: {o: image}}\n";
    assert_eq!(
        many_check(TILES, &format!("{CUT}{see}")).unwrap_err(),
        [many_err("s", "image", why)]
    );
    assert_eq!(
        many_check("{name: tiles, type: image, wire: a.tiles}", CUT).unwrap_err(),
        [many_err("output", "tiles", why)]
    );
    // a step that gathers many is not built yet, whatever its wire carries
    let mut c = many_cat();
    c.many.insert("see".into(), ["image".to_string()].into());
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}]\nnodes:\n{}",
        see.replace("a.tiles", "input.image")
    ))
    .unwrap();
    assert_eq!(check(&r, &c).unwrap_err(), [many_err("s", "image", why)]);
}

#[test]
fn a_one_to_many_step_has_one_output_reads_recipe_inputs_and_is_alone() {
    let pair = CUT.replace("name: cut", "name: pair");
    let one = "a one-to-many step has exactly one output";
    assert_eq!(
        many_check(TILES, &pair).unwrap_err(),
        [many_err("a", "tiles", one)]
    );

    let see = "  - {id: s, name: see, inputs: {image: input.image}, outputs: {o: image}}\n";
    let behind = CUT.replace("image: input.image", "image: s.o");
    assert_eq!(
        many_check(TILES, &format!("{see}{behind}")).unwrap_err(),
        [many_err(
            "a",
            "image",
            "a one-to-many step reads recipe inputs only"
        )]
    );

    let second = CUT.replace("id: a", "id: b");
    assert_eq!(
        many_check(TILES, &format!("{CUT}{second}")).unwrap_err(),
        [many_err(
            "b",
            "tiles",
            "a recipe has at most one one-to-many step"
        )]
    );
}

#[test]
fn a_one_to_many_step_must_feed_a_files_output() {
    let unread = |r: Result<Plan, Vec<CheckError>>| match r.unwrap_err().as_slice() {
        [CheckError::Many { node, port, why }] => {
            assert_eq!((node.as_str(), port.as_str()), ("a", "tiles"));
            assert!(why.contains("type: files, wire: <node>.<port>"), "{why}");
        }
        e => panic!("{e:?}"),
    };
    unread(many_check("", CUT));
    // another output does not read it
    let see = "  - {id: s, name: see, inputs: {image: input.image}, outputs: {o: image}}\n";
    unread(many_check(
        "{name: one, type: image, wire: s.o}",
        &format!("{CUT}{see}"),
    ));
}

#[test]
fn files_is_a_type_of_recipe_outputs_only() {
    let unknown = |node: &str, port: &str| CheckError::UnknownPort {
        node: node.into(),
        port: port.into(),
    };
    let e = many_check(TILES, &CUT.replace("tiles: image", "tiles: files")).unwrap_err();
    assert!(e.contains(&unknown("a", "tiles")), "{e:?}");
    let r = Recipe::from_yaml(
        "name: t\nversion: 1\nmeter: page\ninputs: [{name: old, type: files}]\nnodes: []\n",
    )
    .unwrap();
    assert_eq!(
        check(&r, &many_cat()).unwrap_err(),
        [unknown("input", "old")]
    );
}

#[test]
fn params_are_checked_against_the_transforms_options() {
    let with = |params: &str| {
        many_check(
            TILES,
            &CUT.replace("id: a,", &format!("id: a, params: {params},")),
        )
    };
    let bad = |params: &str| match with(params).unwrap_err().as_slice() {
        [CheckError::BadParams { node, path, why }] => {
            assert_eq!(node, "a");
            (path.clone(), why.clone())
        }
        e => panic!("{e:?}"),
    };
    let (path, why) = bad("{flaten: true}");
    assert!(path == "/" && why.contains("flaten"), "{path} {why}");
    assert_eq!(bad("{pad: -1}").0, "/pad");
    assert_eq!(bad("[]").0, "/");
    assert!(with("{flatten: true, pad: 3}").is_ok());
    // not resolved yet: the values are not known
    assert!(with("{flaten: \"${params.x}\"}").is_ok());

    // no params is no options, not a null
    let mut c = many_cat();
    c.options.get_mut("cut").unwrap()["required"] = serde_json::json!(["pad"]);
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}, {{name: page, type: tsdo}}]\noutputs: [{TILES}]\nnodes:\n{CUT}"
    ))
    .unwrap();
    let e = check(&r, &c).unwrap_err();
    assert!(
        matches!(&e[..], [CheckError::BadParams { why, .. }] if why.contains("pad")),
        "{e:?}"
    );
}

#[test]
fn the_engines_own_priority_is_not_an_option_of_a_model_transform() {
    let mut c = many_cat();
    let closed = c.options["cut"].clone();
    c.options.insert("see".into(), closed);
    let with = |priority: &str| {
        Recipe::from_yaml(&format!(
            "name: t\nversion: 1\nmeter: page\nmodels: {{vllm: {{model: org/m}}}}\ninputs: [{{name: image, type: image}}]\nnodes:\n  - {{id: s, name: see, params: {{priority: {priority}}}, inputs: {{image: input.image}}, outputs: {{o: image}}}}\n"
        ))
        .unwrap()
    };
    assert!(check(&with("2"), &c).is_err());
    c.model_transforms.insert("see".into());
    assert!(check(&with("2"), &c).is_ok());
    // but it must be a whole number, as the run reads it
    let e = check(&with("high"), &c).unwrap_err();
    assert!(
        matches!(&e[..], [CheckError::BadParams { path, .. }] if path == "/priority"),
        "{e:?}"
    );
}

#[test]
fn a_one_to_many_step_is_no_model_transform() {
    let mut c = many_cat();
    c.model_transforms.insert("cut".into());
    let r = Recipe::from_yaml(&format!(
        "name: t\nversion: 1\nmeter: page\nmodels: {{vllm: {{model: org/m}}}}\ninputs: [{{name: image, type: image}}, {{name: page, type: tsdo}}]\noutputs: [{TILES}]\nnodes:\n{CUT}"
    ))
    .unwrap();
    let why = "a one-to-many step cannot be a model transform yet";
    assert_eq!(check(&r, &c).unwrap_err(), [many_err("a", "tiles", why)]);
}

#[test]
fn a_contract_service_returns_no_file_and_no_files_but_may_return_a_page_document() {
    let mut c = cat();
    let k = "{path: /p, request: json, inputs: {page: tsdo}, outputs: {o: tsdo}}";
    c.contracts
        .insert("seg".into(), serde_yaml::from_str(k).unwrap());
    assert!(check(&Recipe::from_yaml(OK).unwrap(), &c).is_ok());
    for ty in ["file", "files"] {
        let mut c = cat();
        let k =
            format!("{{path: /p, request: image, inputs: {{image: image}}, outputs: {{o: {ty}}}}}");
        c.contracts
            .insert("seg".into(), serde_yaml::from_str(&k).unwrap());
        let e = check(&Recipe::from_yaml(OK).unwrap(), &c).unwrap_err();
        assert!(
            matches!(&e[..], [CheckError::BadContract { service, field: "outputs", .. }] if service == "seg"),
            "{e:?}"
        );
    }
}

/// A step can say that it does without an input. In a recipe that starts from a document there is no image to wire.
#[test]
fn an_input_that_need_not_be_there_may_stay_unwired() {
    let mut c = many_cat();
    c.many.clear();
    let sig = ServiceSig {
        inputs: [
            ("image".to_string(), PortType::Image),
            ("page".into(), PortType::Tsdo),
        ]
        .into(),
        outputs: [("o".to_string(), PortType::Json)].into(),
    };
    c.transforms.insert("ask".into(), sig);
    let recipe = |ins: &str| {
        let text = format!(
            "name: r\nversion: 1\nmeter: page\ninputs: [{{name: page, type: tsdo}}]\noutputs: [{{name: o, type: json, wire: a.o}}]\nnodes:\n  - {{id: a, name: ask, inputs: {{{ins}}}, outputs: {{o: json}}}}\n"
        );
        Recipe::from_yaml(&text).unwrap()
    };
    let unwired = |port: &str| CheckError::UnwiredInput {
        node: "a".into(),
        port: port.into(),
    };
    // demanded: refused before any page
    let e = check(&recipe("page: input.page"), &c).unwrap_err();
    assert_eq!(e, [unwired("image")]);
    c.optional
        .insert("ask".into(), ["image".to_string()].into());
    check(&recipe("page: input.page"), &c).unwrap();
    // the other one is still needed, and one that is wired is still held to its type
    assert_eq!(check(&recipe(""), &c).unwrap_err(), [unwired("page")]);
    let e = check(&recipe("page: input.page, image: input.page"), &c).unwrap_err();
    assert!(matches!(&e[..], [CheckError::TypeMismatch { .. }]), "{e:?}");
}
