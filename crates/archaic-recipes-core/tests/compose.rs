use archaic_recipes_core::*;
use serde_json::json;
use std::collections::BTreeMap;

fn sig(i: &[(&str, PortType)], o: &[(&str, PortType)]) -> ServiceSig {
    let m = |x: &[(&str, PortType)]| x.iter().map(|(k, t)| (k.to_string(), *t)).collect();
    ServiceSig {
        inputs: m(i),
        outputs: m(o),
    }
}

fn cat() -> Catalogue {
    use PortType::*;
    let mut c = Catalogue::default();
    c.services.insert(
        "pero".into(),
        sig(&[("image", Image)], &[("pero", PeroResult)]),
    );
    c.services
        .insert("extra".into(), sig(&[("image", Image)], &[("note", Text)]));
    c.transforms.insert(
        "to_alto".into(),
        sig(&[("pero", PeroResult)], &[("alto", Alto)]),
    );
    c.transforms.insert(
        "mk_page".into(),
        sig(&[("pero", PeroResult)], &[("page", Tsdo)]),
    );
    c.transforms
        .insert("to_text".into(), sig(&[("alto", Alto)], &[("text", Text)]));
    c.transforms
        .insert("shout".into(), sig(&[("text", Text)], &[("text", Text)]));
    c
}

/// reader: image in; alto, page and note out. `note` comes from its own service.
const READER: &str = r#"
name: reader
version: 2
meter: page
params:
  - {name: mode, type: enum, default: plain, values: [plain, fancy], doc: "how"}
  - {name: n, type: int, default: 1, min: 1, max: 9, doc: "how many"}
inputs: [{name: image, type: image}]
outputs:
  - {name: alto, type: alto, wire: fmt.alto}
  - {name: page, type: tsdo, wire: mk.page}
  - {name: note, type: text, wire: extra.note}
  - {name: image, type: image, wire: input.image}
nodes:
  - {id: ocr, service: pero, path: /p, inputs: {image: input.image}, outputs: {pero: pero_result}}
  - {id: fmt, name: to_alto, params: {mode: "${params.mode}", n: "${params.n}"}, inputs: {pero: ocr.pero}, outputs: {alto: alto}}
  - {id: mk, name: mk_page, inputs: {pero: ocr.pero}, outputs: {page: tsdo}}
  - {id: extra, service: extra, path: /x, inputs: {image: input.image}, outputs: {note: text}}
"#;

fn outer(node: &str, outputs: &str) -> String {
    format!(
        r#"
name: outer
version: 1
meter: page
params:
  - {{name: how, type: enum, default: plain, values: [plain, fancy], doc: "how"}}
  - {{name: big, type: int, default: 5, min: 1, max: 100, doc: "big"}}
  - {{name: on, type: bool, default: true, doc: "on"}}
inputs: [{{name: image, type: image}}]
outputs: {outputs}
nodes:
  - {node}
"#
    )
}

fn find(extra: &[(&str, u32, &str)]) -> impl Fn(&str, u32) -> Option<Recipe> + use<> {
    let mut all: BTreeMap<(String, u32), String> = BTreeMap::new();
    all.insert(("reader".into(), 2), READER.into());
    for (n, v, y) in extra {
        all.insert((n.to_string(), *v), y.to_string());
    }
    move |n, v| Recipe::from_yaml(all.get(&(n.to_string(), v))?).ok()
}

const READ: &str =
    "{id: read, recipe: reader, version: 2, inputs: {image: input.image}, outputs: {alto: alto}}";
const ALTO_OUT: &str = "[{name: alto, type: alto, wire: read.alto}]";

fn compose(y: &str) -> Result<(Recipe, Vec<Part>), ComposeError> {
    Recipe::from_yaml(y)
        .unwrap()
        .compose(&RunParams::default(), &find(&[]))
}

fn ids(r: &Recipe) -> Vec<&str> {
    r.nodes.iter().map(|n| n.id.as_str()).collect()
}

#[test]
fn only_what_an_output_asks_for_is_kept_and_checks() {
    let (r, parts) = compose(&outer(READ, ALTO_OUT)).unwrap();
    assert_eq!(ids(&r), ["read--ocr", "read--fmt"]);
    assert_eq!(r.outputs[0].wire.as_ref().unwrap().from, "read--fmt.alto");
    assert!(check(&r, &cat()).is_ok());
    // the service of the step that nobody asked for is not required
    assert_eq!(
        r.service_requirements().keys().collect::<Vec<_>>(),
        ["pero"]
    );
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].nodes, ["read--ocr", "read--fmt"]);
    assert_eq!(parts[0].params, json!({}));
}

#[test]
fn the_page_can_be_taken_and_the_alto_step_does_not_run() {
    let node = "{id: read, recipe: reader, version: 2, inputs: {image: input.image}, outputs: {page: tsdo}}";
    let (r, _) = compose(&outer(node, "[{name: page, type: tsdo, wire: read.page}]")).unwrap();
    assert_eq!(ids(&r), ["read--ocr", "read--mk"]);
    assert!(check(&r, &cat()).is_ok());
}

#[test]
fn a_step_that_feeds_both_stays_and_one_needed_only_by_a_pruned_one_goes() {
    let y = outer(
        "{id: read, recipe: reader, version: 2, inputs: {image: input.image}, outputs: {page: tsdo, image: image}}\n  - {id: after, name: mk_page, inputs: {pero: read.page}, outputs: {page: tsdo}}",
        "[{name: page, type: tsdo, wire: read.page}]",
    );
    // `after` reads a tsdo where mk_page wants a pero_result: the type is what is refused, not the pruning
    let (_, _) = (y, ());
    let two = r#"
name: two
version: 1
meter: page
inputs: [{name: image, type: image}]
outputs:
  - {name: alto, type: alto, wire: fmt.alto}
  - {name: page, type: tsdo, wire: mk.page}
nodes:
  - {id: ocr, service: pero, path: /p, inputs: {image: input.image}, outputs: {pero: pero_result}}
  - {id: fmt, name: to_alto, inputs: {pero: ocr.pero}, outputs: {alto: alto}}
  - {id: mk, name: mk_page, inputs: {pero: ocr.pero}, outputs: {page: tsdo}}
  - {id: txt, name: to_text, inputs: {alto: fmt.alto}, outputs: {text: text}}
"#;
    let y = outer(
        "{id: t, recipe: two, version: 1, inputs: {image: input.image}, outputs: {page: tsdo}}",
        "[{name: page, type: tsdo, wire: t.page}]",
    );
    let (r, _) = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default(), &find(&[("two", 1, two)]))
        .unwrap();
    // ocr feeds mk (kept) and fmt (not asked for); fmt and txt go
    assert_eq!(ids(&r), ["t--ocr", "t--mk"]);
}

#[test]
fn a_recipe_without_such_a_step_is_what_resolve_gives() {
    let y = "name: p\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: [{name: alto, type: alto, wire: a.alto}]\nnodes:\n  - {id: o, service: pero, path: /p, inputs: {image: input.image}, outputs: {pero: pero_result}}\n  - {id: a, name: to_alto, inputs: {pero: o.pero}, outputs: {alto: alto}}\n";
    let r = Recipe::from_yaml(y).unwrap();
    let (c, parts) = r.compose(&RunParams::default(), &find(&[])).unwrap();
    assert_eq!(c, r.resolve(&RunParams::default()).unwrap());
    assert!(parts.is_empty());
}

#[test]
fn the_same_recipe_twice_with_other_values() {
    let y = outer(
        "{id: a, recipe: reader, version: 2, params: {mode: fancy, n: \"${params.big}\"}, inputs: {image: input.image}, outputs: {alto: alto}}\n  - {id: b, recipe: reader, version: 2, params: {mode: \"${params.how}\"}, inputs: {image: input.image}, outputs: {alto: alto}}",
        "[{name: one, type: alto, wire: a.alto}, {name: two, type: alto, wire: b.alto}]",
    );
    let (r, parts) = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default().set("how", "fancy"), &find(&[]))
        .unwrap();
    assert_eq!(ids(&r), ["a--ocr", "a--fmt", "b--ocr", "b--fmt"]);
    let p = |id: &str| r.nodes.iter().find(|n| n.id == id).unwrap().params.clone();
    assert_eq!(p("a--fmt"), json!({"mode": "fancy", "n": 5}));
    assert_eq!(p("b--fmt"), json!({"mode": "fancy", "n": 1}));
    assert_eq!(parts[0].params, json!({"mode": "fancy", "n": 5}));
    assert!(check(&r, &cat()).is_ok());
}

#[test]
fn a_value_that_does_not_fit_is_named_by_the_outer_parameter_too() {
    let y = outer(
        "{id: read, recipe: reader, version: 2, params: {n: \"${params.big}\"}, inputs: {image: input.image}, outputs: {alto: alto}}",
        ALTO_OUT,
    );
    let e = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default().set("big", 50), &find(&[]))
        .unwrap_err();
    let said = e.to_string();
    assert!(
        said.contains("`n`") && said.contains("`big`") && said.contains("read"),
        "{said}"
    );
    let y = outer(
        "{id: read, recipe: reader, version: 2, params: {nope: 1}, inputs: {image: input.image}, outputs: {alto: alto}}",
        ALTO_OUT,
    );
    let Err(ComposeError::Inner { error, .. }) = compose(&y) else {
        panic!("not refused")
    };
    assert!(matches!(*error, ParamError::Unknown(_)));
}

#[test]
fn a_composed_step_can_be_switched_off() {
    let node = "{id: read, recipe: reader, version: 2, when: \"${params.on}\", inputs: {image: input.image}, outputs: {image: image}}";
    let y = outer(node, "[{name: same, type: image, wire: read.image}]");
    let (r, _) = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default().set("on", false), &find(&[]))
        .unwrap();
    // off: what read `read.image` reads the image the step was given
    assert!(r.nodes.is_empty());
    assert_eq!(r.outputs[0].wire.as_ref().unwrap().from, "input.image");
    // off with nothing to stand in for its output: refused, not ignored
    let y = outer(&node.replace("image: image", "alto: alto"), ALTO_OUT);
    let e = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default().set("on", false), &find(&[]))
        .unwrap_err();
    assert!(
        matches!(e, ComposeError::Param(ParamError::NoBypass { .. })),
        "{e}"
    );
}

#[test]
fn what_is_wrong_is_said() {
    let e = |node: &str| compose(&outer(node, ALTO_OUT)).unwrap_err();
    assert!(matches!(
        e(&READ.replace("version: 2", "version: 9")),
        ComposeError::NotFound { .. }
    ));
    assert!(matches!(
        e(&READ.replace("recipe: reader", "recipe: nobody")),
        ComposeError::NotFound { .. }
    ));
    assert!(matches!(
        e(&READ.replace("alto: alto", "alto: text")),
        ComposeError::Type { .. }
    ));
    assert!(matches!(
        e(&READ.replace("alto: alto", "gone: text")),
        ComposeError::Port { .. }
    ));
    assert!(matches!(
        e(&READ.replace("{image: input.image}", "{}")),
        ComposeError::Port { .. }
    ));
    assert!(matches!(
        e(&READ.replace(
            "{image: input.image}",
            "{image: input.image, x: input.image}"
        )),
        ComposeError::Port { .. }
    ));
    let two = "{id: read, recipe: reader, version: 2, inputs: {image: input.image}, outputs: {alto: alto}}\n  - {id: read--ocr, service: pero, path: /p, inputs: {image: input.image}, outputs: {pero: pero_result}}";
    assert!(matches!(e(two), ComposeError::Id { .. }));
    let dup = "{id: read, recipe: reader, version: 2, inputs: {image: input.image}, outputs: {alto: alto}}\n  - {id: read, name: to_text, inputs: {alto: input.image}, outputs: {text: text}}";
    assert!(matches!(e(dup), ComposeError::Collision(_)));
}

#[test]
fn a_recipe_that_contains_itself_is_refused_also_over_others() {
    let a = "name: a\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: [{name: alto, type: alto, wire: x.alto}]\nnodes:\n  - {id: x, recipe: b, version: 1, inputs: {image: input.image}, outputs: {alto: alto}}\n";
    let b = a
        .replace("name: a", "name: b")
        .replace("recipe: b", "recipe: a");
    let y = outer(
        "{id: read, recipe: a, version: 1, inputs: {image: input.image}, outputs: {alto: alto}}",
        ALTO_OUT,
    );
    let found = find(&[("a", 1, a), ("b", 1, &b)]);
    let e = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default(), &found)
        .unwrap_err();
    let ComposeError::Cycle { path, .. } = e else {
        panic!("{e}")
    };
    assert!(path.contains("a v1 -> b v1 -> a v1"), "{path}");
    // itself
    let me = a.replace("recipe: b", "recipe: a");
    let y = outer(
        "{id: read, recipe: a, version: 1, inputs: {image: input.image}, outputs: {alto: alto}}",
        ALTO_OUT,
    );
    let found = find(&[("a", 1, &me)]);
    assert!(matches!(
        Recipe::from_yaml(&y)
            .unwrap()
            .compose(&RunParams::default(), &found),
        Err(ComposeError::Cycle { .. })
    ));
}

#[test]
fn depth_is_limited_and_nested_recipes_work_below_it() {
    let level = |n: usize| {
        let below = if n == 0 {
            "{id: x, recipe: reader, version: 2, inputs: {image: input.image}, outputs: {alto: alto}}".to_string()
        } else {
            format!(
                "{{id: x, recipe: l{}, version: 1, inputs: {{image: input.image}}, outputs: {{alto: alto}}}}",
                n - 1
            )
        };
        format!(
            "name: l{n}\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}]\noutputs: [{{name: alto, type: alto, wire: x.alto}}]\nnodes:\n  - {below}\n"
        )
    };
    let recipes: Vec<String> = (0..7).map(level).collect();
    let owned: Vec<(String, u32, String)> = recipes
        .iter()
        .enumerate()
        .map(|(i, y)| (format!("l{i}"), 1, y.clone()))
        .collect();
    let extra: Vec<(&str, u32, &str)> = owned
        .iter()
        .map(|(n, v, y)| (n.as_str(), *v, y.as_str()))
        .collect();
    let found = find(&extra);
    let top = |n: usize| {
        outer(
            &format!(
                "{{id: read, recipe: l{n}, version: 1, inputs: {{image: input.image}}, outputs: {{alto: alto}}}}"
            ),
            ALTO_OUT,
        )
    };
    let (r, parts) = Recipe::from_yaml(&top(1))
        .unwrap()
        .compose(&RunParams::default(), &found)
        .unwrap();
    assert_eq!(ids(&r), ["read--x--x--ocr", "read--x--x--fmt"]);
    assert_eq!(
        parts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["read", "read--x", "read--x--x"]
    );
    assert!(check(&r, &cat()).is_ok());
    let e = Recipe::from_yaml(&top(6))
        .unwrap()
        .compose(&RunParams::default(), &found)
        .unwrap_err();
    assert!(matches!(e, ComposeError::Depth { .. }), "{e}");
}

#[test]
fn models_of_an_inner_recipe_are_the_outers_and_clash_when_they_differ() {
    let with = |m: &str| {
        READER.replace(
            "nodes:",
            &format!("models:\n  vllm: {{model: {m}}}\nnodes:"),
        )
    };
    let y = outer(READ, ALTO_OUT).replace("nodes:", "models:\n  vllm: {model: big}\nnodes:");
    let r = Recipe::from_yaml(&y).unwrap();
    let a = with("small");
    let e = r
        .compose(&RunParams::default(), &find(&[("reader", 2, &a)]))
        .unwrap_err();
    assert!(matches!(e, ComposeError::Model { .. }));
    let a = with("big");
    assert!(
        r.compose(&RunParams::default(), &find(&[("reader", 2, &a)]))
            .is_ok()
    );
    // inner models come along only while a step that may use one is left
    let y = outer(READ, ALTO_OUT);
    let a = with("small");
    let (c, _) = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default(), &find(&[("reader", 2, &a)]))
        .unwrap();
    assert_eq!(c.model_requirements().len(), 1);
    let y = outer(
        "{id: read, recipe: reader, version: 2, inputs: {image: input.image}, outputs: {image: image}}",
        "[{name: same, type: image, wire: read.image}]",
    );
    let (c, _) = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default(), &find(&[("reader", 2, &a)]))
        .unwrap();
    assert!(c.model_requirements().is_empty() && c.nodes.is_empty());
}

#[test]
fn an_internal_output_is_taken_by_a_composer_and_left_out_of_a_recipe_run_alone() {
    let inner = READER.replace(
        "{name: page, type: tsdo, wire: mk.page}",
        "{name: page, type: tsdo, wire: mk.page, internal: true}",
    );
    // run alone: the output and the step that only fed it are gone, what the others read stays
    let alone = Recipe::from_yaml(&inner).unwrap();
    let (a, parts) = alone.compose(&RunParams::default(), &find(&[])).unwrap();
    assert!(parts.is_empty());
    assert_eq!(
        a.outputs
            .iter()
            .map(|o| o.name.as_str())
            .collect::<Vec<_>>(),
        ["alto", "note", "image"]
    );
    assert_eq!(ids(&a), ["ocr", "fmt", "extra"]);
    assert!(check(&a, &cat()).is_ok());
    // a program that only resolves and checks is told, and does not write it for every page
    let raw = alone.resolve(&RunParams::default()).unwrap();
    assert!(
        check(&raw, &cat())
            .unwrap_err()
            .iter()
            .any(|e| matches!(e, CheckError::NotAnOutput { .. }))
    );
    // taken by a recipe that composes it
    let node = "{id: read, recipe: reader, version: 2, inputs: {image: input.image}, outputs: {page: tsdo}}";
    let y = outer(node, "[{name: page, type: tsdo, wire: read.page}]");
    let (c, _) = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default(), &find(&[("reader", 2, &inner)]))
        .unwrap();
    assert_eq!(ids(&c), ["read--ocr", "read--mk"]);
    assert!(check(&c, &cat()).is_ok());
}

#[test]
fn an_unfolded_recipe_step_is_refused_by_check() {
    let r = Recipe::from_yaml(&outer(READ, ALTO_OUT)).unwrap();
    let errs = check(&r, &cat()).unwrap_err();
    assert!(errs.contains(&CheckError::NotComposed("read".into())));
}

/// Inner recipes written half: none of them may bring the program down.
#[test]
fn broken_inner_recipes_are_errors_and_never_a_panic() {
    let broken = [
        READER.replace(
            "{image: input.image}, outputs: {pero: pero_result}}",
            "{image: input.zzz}, outputs: {pero: pero_result}}",
        ),
        READER.replace(
            "inputs: {pero: ocr.pero}, outputs: {alto: alto}",
            "inputs: {pero: gone.pero}, outputs: {alto: alto}",
        ),
        READER.replace("wire: fmt.alto", "wire: nothing.alto"),
        READER.replace("wire: fmt.alto", "wire: input.zzz"),
        READER.replace("wire: fmt.alto", "wire: nodot"),
        READER.replace("wire: fmt.alto", "wire: \"\""),
        READER.replace(
            "inputs: {pero: ocr.pero}, outputs: {alto: alto}",
            "inputs: {pero: ocr}, outputs: {alto: alto}",
        ),
        READER.replace("{id: mk,", "{id: \"\","),
        READER.replace("{id: mk,", "{id: ocr,"),
        READER.replace("{id: mk,", "{id: a--b,"),
        READER.replace(
            "outputs: {pero: pero_result}",
            "outputs: {other: pero_result}",
        ),
        READER.replace("wire: fmt.alto", "wire: fmt."),
        READER.replace("wire: fmt.alto", "wire: .alto"),
        READER.replace(
            "inputs: [{name: image, type: image}]",
            "inputs: [{name: image, type: image}, {name: image, type: image}]",
        ),
    ];
    for (i, y) in broken.iter().enumerate() {
        let Ok(r) = Recipe::from_yaml(y) else {
            continue;
        };
        let _ = r;
        for outputs in [ALTO_OUT, "[{name: page, type: tsdo, wire: read.page}]"] {
            let node = if outputs == ALTO_OUT {
                READ.to_string()
            } else {
                READ.replace("alto: alto", "page: tsdo")
            };
            let found = find(&[("reader", 2, y)]);
            let out = Recipe::from_yaml(&outer(&node, outputs))
                .unwrap()
                .compose(&RunParams::default(), &found);
            assert!(
                out.is_err() || check(&out.unwrap().0, &cat()).is_err(),
                "case {i} was taken for sound"
            );
        }
    }
}

#[test]
fn a_recipe_step_refuses_what_it_has_no_use_for() {
    // a step made by a program, not read from text
    type Set = fn(&mut Node);
    let set: [(&str, Set); 10] = [
        ("concurrency", |n| n.concurrency = 4),
        ("retries", |n| n.retries = 2),
        ("model", |n| n.model = Some("m".into())),
        ("timeout_secs", |n| n.timeout_secs = Some(5)),
        ("optional", |n| n.optional = vec!["alto".into()]),
        ("uses", |n| n.uses = vec!["x".into()]),
        ("each", |n| n.each = Some(Each::Line)),
        ("select", |n| n.select = Some("s".into())),
        ("window", |n| n.window = 1),
        ("headers", |n| {
            n.headers.insert("a".into(), "b".into());
        }),
    ];
    for (field, f) in set {
        let mut r = Recipe::from_yaml(&outer(READ, ALTO_OUT)).unwrap();
        f(&mut r.nodes[0]);
        match r.compose(&RunParams::default(), &find(&[])) {
            Err(ComposeError::Unusable { field: g, .. }) => assert_eq!(g, field),
            other => panic!("{field}: {other:?}"),
        }
    }
    // keys that would turn it into another kind of step are refused where the recipe is read
    for extra in [
        "path: /x",
        "service: pero",
        "name: to_alto",
        "concurrency: 4",
        "retries: 1",
    ] {
        let node = READ.replace("version: 2,", &format!("version: 2, {extra},"));
        let e = Recipe::from_yaml(&outer(&node, ALTO_OUT))
            .unwrap_err()
            .to_string();
        assert!(e.contains("no use for"), "{extra}: {e}");
    }
}

#[test]
fn dashes_in_an_id_are_refused_where_recipes_are_put_together() {
    let own = format!(
        "{READ}\n  - {{id: read--x, name: to_text, inputs: {{alto: read.alto}}, outputs: {{text: text}}}}"
    );
    assert!(matches!(
        compose(&outer(&own, ALTO_OUT)),
        Err(ComposeError::Id { .. })
    ));
}

#[test]
fn the_size_is_counted_while_the_recipes_are_put_together() {
    // 60 steps of a recipe that has 60 steps of another, four deep: 60^4 steps if it were done
    let level = |n: usize| {
        let steps: Vec<String> = (0..60)
            .map(|i| if n == 0 {
                format!("{{id: s{i}, recipe: reader, version: 2, inputs: {{image: input.image}}, outputs: {{alto: alto}}}}")
            } else {
                format!("{{id: s{i}, recipe: l{}, version: 1, inputs: {{image: input.image}}, outputs: {{alto: alto}}}}", n - 1)
            })
            .collect();
        format!(
            "name: l{n}\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}]\noutputs: [{{name: alto, type: alto, wire: s0.alto}}]\nnodes:\n  - {}\n",
            steps.join("\n  - ")
        )
    };
    let owned: Vec<(String, u32, String)> =
        (0..3).map(|i| (format!("l{i}"), 1, level(i))).collect();
    let extra: Vec<(&str, u32, &str)> = owned
        .iter()
        .map(|(n, v, y)| (n.as_str(), *v, y.as_str()))
        .collect();
    let found = find(&extra);
    let top = outer(
        "{id: read, recipe: l2, version: 1, inputs: {image: input.image}, outputs: {alto: alto}}",
        ALTO_OUT,
    );
    let t = std::time::Instant::now();
    let e = Recipe::from_yaml(&top)
        .unwrap()
        .compose(&RunParams::default(), &found)
        .unwrap_err();
    assert!(matches!(e, ComposeError::Size(_)), "{e}");
    assert!(
        t.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn a_model_clash_with_a_part_that_is_left_out_is_no_clash() {
    let with = |m: &str| {
        READER.replace(
            "nodes:",
            &format!("models:\n  vllm: {{model: {m}}}\nnodes:"),
        )
    };
    let (small, big) = (with("small"), with("big"));
    // `a` gives only its image; its step that could ask for a model is gone, so its entry is too
    let y = outer(
        "{id: a, recipe: small, version: 1, inputs: {image: input.image}, outputs: {image: image}}\n  - {id: b, recipe: big, version: 1, inputs: {image: input.image}, outputs: {alto: alto}}",
        "[{name: alto, type: alto, wire: b.alto}, {name: same, type: image, wire: a.image}]",
    );
    let (small, big) = (
        small
            .replace("name: reader", "name: small")
            .replace("version: 2", "version: 1"),
        big.replace("name: reader", "name: big")
            .replace("version: 2", "version: 1"),
    );
    let found = find(&[("small", 1, &small), ("big", 1, &big)]);
    let (c, _) = Recipe::from_yaml(&y)
        .unwrap()
        .compose(&RunParams::default(), &found)
        .unwrap();
    assert_eq!(c.model_requirements()["vllm"].model, "big");
    // both asked for: refused
    let y = y
        .replace("outputs: {image: image}", "outputs: {alto: alto}")
        .replace("wire: a.image", "wire: a.alto")
        .replace("type: image, wire", "type: alto, wire");
    assert!(matches!(
        Recipe::from_yaml(&y)
            .unwrap()
            .compose(&RunParams::default(), &found),
        Err(ComposeError::Model { .. })
    ));
}

#[test]
fn ids_that_check_refuses_or_that_would_blur_the_inner_ones_are_refused_after_composing_too() {
    for id in ["input", "output", "a-", "-a", "a--b"] {
        let own = format!(
            "{READ}\n  - {{id: {id}, name: to_text, inputs: {{alto: read.alto}}, outputs: {{text: text}}}}"
        );
        let e = compose(&outer(&own, ALTO_OUT)).unwrap_err();
        assert!(matches!(e, ComposeError::Id { .. }), "{id}: {e}");
    }
    // a key that is quoted, as JSON writes it, is looked at too
    let y = outer(
        &READ
            .replace("recipe: reader", "\"recipe\": reader")
            .replace("version: 2,", "version: 2, retires: 3,"),
        ALTO_OUT,
    );
    assert!(
        Recipe::from_yaml(&y)
            .unwrap_err()
            .to_string()
            .contains("no use for")
    );
}

/// A recipe whose model is chosen from the catalogue, used as a step: the choice goes up to the outer recipe like any parameter.
const SPLIT: &str = r#"
name: split
version: 1
meter: page
params:
  - {name: model, type: enum, default: "mlflow:a@1", values_from: {models_for: splitter}, doc: "the model"}
inputs: [{name: page, type: tsdo}]
outputs: [{name: page, type: tsdo, wire: s.page}]
models:
  chosen: {service: splitter, model: "${params.model}", source: mlflow}
nodes:
  - {id: s, service: splitter, model: chosen, path: /page, inputs: {page: input.page}, outputs: {page: tsdo}}
"#;

#[test]
fn the_model_chosen_for_a_step_comes_from_the_outer_recipes_parameter() {
    let outer = r#"
name: outer
version: 1
meter: page
params:
  - {name: model, type: enum, default: "mlflow:a@1", values_from: {models_for: splitter}, doc: "the model"}
inputs: [{name: page, type: tsdo}]
outputs: [{name: page, type: tsdo, wire: sp.page}]
nodes:
  - {id: sp, recipe: split, version: 1, params: {model: "${params.model}"}, inputs: {page: input.page}, outputs: {page: tsdo}}
"#;
    let find =
        |n: &str, v: u32| (n == "split" && v == 1).then(|| Recipe::from_yaml(SPLIT).unwrap());
    let o = Recipe::from_yaml(outer).unwrap();
    let run = |m: &str| {
        let p = RunParams::default().set("model", m);
        o.compose(&p, &find).map(|(r, _)| r)
    };
    let r = run("mlflow:b@4").unwrap();
    assert_eq!(r.models["chosen"].model, "mlflow:b@4");
    assert_eq!(r.models["chosen"].service.as_deref(), Some("splitter"));
    // the inner step keeps naming the entry
    assert_eq!(r.nodes[0].model.as_deref(), Some("chosen"));
    // the default, when nobody chose
    let d = o.compose(&RunParams::default(), &find).unwrap().0;
    assert_eq!(d.models["chosen"].model, "mlflow:a@1");
    // a malformed choice is refused where it is made
    assert!(run("two words").is_err());
}

#[test]
fn a_choice_nobody_made_goes_up_as_none_and_the_composed_recipe_still_checks() {
    let inner = SPLIT.replace("default: \"mlflow:a@1\"", "default: null");
    let outer = r#"
name: outer
version: 1
meter: page
params:
  - {name: model, type: enum, default: null, values_from: {models_for: splitter}, doc: "the model"}
inputs: [{name: page, type: tsdo}]
outputs: [{name: page, type: tsdo, wire: sp.page}]
nodes:
  - {id: sp, recipe: split, version: 1, params: {model: "${params.model}"}, inputs: {page: input.page}, outputs: {page: tsdo}}
"#;
    let find =
        |n: &str, v: u32| (n == "split" && v == 1).then(|| Recipe::from_yaml(&inner).unwrap());
    let o = Recipe::from_yaml(outer).unwrap();
    let (r, _) = o.compose(&RunParams::default(), &find).unwrap();
    assert_eq!(r.not_chosen(), ["model"]);
    let mut c = Catalogue::default();
    c.services.insert(
        "splitter".into(),
        sig(&[("page", PortType::Tsdo)], &[("page", PortType::Tsdo)]),
    );
    assert!(check(&r, &c).is_ok(), "{:?}", check(&r, &c));
    // chosen at the outer recipe, it is chosen in the step
    let (r, _) = o
        .compose(&RunParams::default().set("model", "mlflow:b@4"), &find)
        .unwrap();
    assert!(r.not_chosen().is_empty());
    assert_eq!(r.models["chosen"].model, "mlflow:b@4");
}

// What nobody has chosen is named by the parameter a person can set: the outer one, over any depth.
const NULL_SPLIT: &str = r#"
name: split
version: 1
meter: page
params:
  - {name: model, type: enum, default: null, values_from: {models_for: splitter}, doc: "the model"}
inputs: [{name: page, type: tsdo}]
outputs: [{name: page, type: tsdo, wire: s.page}]
models:
  chosen: {service: splitter, model: "${params.model}", source: mlflow}
nodes:
  - {id: s, service: splitter, model: chosen, path: /page, inputs: {page: input.page}, outputs: {page: tsdo}}
"#;

fn outer_of(name: &str, step: &str, recipe: &str, param: &str, given: &str) -> String {
    format!(
        r#"
name: {name}
version: 1
meter: page
params:
  - {{name: {param}, type: enum, default: null, values_from: {{models_for: splitter}}, doc: "the model"}}
inputs: [{{name: page, type: tsdo}}]
outputs: [{{name: page, type: tsdo, wire: {step}.page}}]
nodes:
  - {{id: {step}, recipe: {recipe}, version: 1, params: {{{given}}}, inputs: {{page: input.page}}, outputs: {{page: tsdo}}}}
"#
    )
}

fn not_chosen_of(top: &str, all: &[(&str, String)], run: &RunParams) -> Vec<String> {
    let find = |n: &str, v: u32| {
        all.iter()
            .find(|(m, _)| *m == n && v == 1)
            .map(|(_, y)| Recipe::from_yaml(y).unwrap())
    };
    let o = find(top, 1).unwrap();
    o.compose(run, &find).unwrap().0.not_chosen()
}

#[test]
fn what_nobody_chose_is_named_by_the_outer_parameter_of_one_level() {
    let all = [
        ("split", NULL_SPLIT.to_string()),
        (
            "outer",
            outer_of(
                "outer",
                "sp",
                "split",
                "words_model",
                "model: \"${params.words_model}\"",
            ),
        ),
    ];
    let none = RunParams::default();
    assert_eq!(not_chosen_of("outer", &all, &none), ["words_model"]);
    let chosen = RunParams::default().set("words_model", "mlflow:b@4");
    assert!(not_chosen_of("outer", &all, &chosen).is_empty());
}

#[test]
fn what_nobody_chose_is_named_by_the_outermost_parameter_over_two_levels() {
    let all = [
        ("split", NULL_SPLIT.to_string()),
        (
            "middle",
            outer_of(
                "middle",
                "sp",
                "split",
                "blocks_model",
                "model: \"${params.blocks_model}\"",
            ),
        ),
        (
            "top",
            outer_of(
                "top",
                "mid",
                "middle",
                "reader",
                "blocks_model: \"${params.reader}\"",
            ),
        ),
    ];
    assert_eq!(
        not_chosen_of("top", &all, &RunParams::default()),
        ["reader"]
    );
    let chosen = RunParams::default().set("reader", "mlflow:b@4");
    assert!(not_chosen_of("top", &all, &chosen).is_empty());
}

#[test]
fn a_value_fixed_in_the_step_is_not_waiting_and_one_nobody_hands_up_names_its_step() {
    let fixed = [
        ("split", NULL_SPLIT.to_string()),
        (
            "outer",
            outer_of("outer", "join", "split", "unused", "model: \"mlflow:c@2\""),
        ),
    ];
    assert!(not_chosen_of("outer", &fixed, &RunParams::default()).is_empty());
    let nobody = [
        ("split", NULL_SPLIT.to_string()),
        ("outer", outer_of("outer", "join", "split", "unused", "")),
    ];
    assert_eq!(
        not_chosen_of("outer", &nobody, &RunParams::default()),
        ["model in step `join`"]
    );
}

#[test]
fn two_steps_of_one_recipe_with_different_outer_parameters_are_both_named() {
    let outer = r#"
name: outer
version: 1
meter: page
params:
  - {name: first, type: enum, default: null, values_from: {models_for: splitter}, doc: "first"}
  - {name: second, type: enum, default: null, values_from: {models_for: splitter}, doc: "second"}
inputs: [{name: page, type: tsdo}]
outputs: [{name: page, type: tsdo, wire: b.page}]
nodes:
  - {id: a, recipe: split, version: 1, params: {model: "${params.first}"}, inputs: {page: input.page}, outputs: {page: tsdo}}
  - {id: b, recipe: split, version: 1, params: {model: "${params.second}"}, inputs: {page: a.page}, outputs: {page: tsdo}}
"#;
    let all = [
        ("split", NULL_SPLIT.to_string()),
        ("outer", outer.to_string()),
    ];
    assert_eq!(
        not_chosen_of("outer", &all, &RunParams::default()),
        ["first", "second"]
    );
    // one of them chosen: the other is still what is asked for
    let one = RunParams::default().set("first", "mlflow:b@4");
    assert_eq!(not_chosen_of("outer", &all, &one), ["second"]);
}
