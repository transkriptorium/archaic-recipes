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
    assert!(matches!(e(two), ComposeError::Collision(_)));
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
