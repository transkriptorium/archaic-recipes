//! What fits where, as `check` says it.
use archaic_recipes_core::fits::{
    ByDefault, Feed, StepType, between, between_while, gives, sources, turns,
};
use archaic_recipes_core::{
    Catalogue, CheckError, ParamError, PortType, Recipe, RunParams, ServiceSig, check,
};
use std::collections::BTreeMap;

fn sig(i: &[(&str, PortType)], o: &[(&str, PortType)]) -> ServiceSig {
    let m = |p: &[(&str, PortType)]| p.iter().map(|(n, t)| (n.to_string(), *t)).collect();
    ServiceSig {
        inputs: m(i),
        outputs: m(o),
    }
}

fn feed(wire: Option<&str>, fit: usize, optional: bool) -> Feed {
    let wire = wire.map(String::from);
    Feed {
        wire,
        fit,
        optional,
    }
}

fn cat() -> Catalogue {
    use PortType::{Alto, Doc, Image, Json, Layout, PeroResult, Pool};
    let services = [
        ("layout", sig(&[("image", Image)], &[("regions", Layout)])),
        ("pero", sig(&[("image", Image)], &[("pero", PeroResult)])),
    ];
    let transforms = [
        (
            "merge",
            sig(
                &[("pero", PeroResult), ("layout", Layout)],
                &[("alto", Alto)],
            ),
        ),
        ("fix", sig(&[("alto", Doc)], &[("alto", Doc)])),
        ("split", sig(&[("alto", Alto)], &[("page", Pool)])),
        (
            "read",
            sig(&[("page", Pool), ("image", Image)], &[("page", Pool)]),
        ),
        ("all", sig(&[("page", Pool)], &[("page", Pool)])),
        ("join", sig(&[("page", Pool)], &[("alto", Alto)])),
        ("list", sig(&[("layout", Layout)], &[("list", Json)])),
        ("tiles", sig(&[("image", Image)], &[("tiles", Image)])),
        (
            "ask",
            sig(
                &[("hint", Layout), ("image", Image), ("page", Doc)],
                &[("page", Doc)],
            ),
        ),
    ];
    Catalogue {
        services: services.map(|(n, s)| (n.to_string(), s)).into(),
        transforms: transforms.map(|(n, s)| (n.to_string(), s)).into(),
        optional: [(
            "ask".to_string(),
            ["hint".to_string(), "image".to_string()].into(),
        )]
        .into(),
        many: [("tiles".to_string(), ["tiles".to_string()].into())].into(),
        ..Catalogue::default()
    }
}

const STEPS: &str = "
  - {id: pero, service: pero, path: /p, inputs: {image: input.image}, outputs: {pero: pero_result}}
  - {id: layout, service: layout, path: /p, inputs: {image: input.image}, outputs: {regions: layout}}
  - {id: merge, name: merge, inputs: {pero: pero.pero, layout: layout.regions}, outputs: {alto: alto}}
  - {id: fix, name: fix, inputs: {alto: merge.alto}, outputs: {alto: doc}}
  - {id: split, name: split, inputs: {alto: fix.alto}, outputs: {page: pool}}
  - {id: read, name: read, each: line, inputs: {page: split.page, image: input.image}, outputs: {page: pool}}
  - {id: again, name: read, each: line, window: 2, inputs: {page: read.page, image: input.image}, outputs: {page: pool}}
  - {id: join, name: join, inputs: {page: again.page}, outputs: {alto: alto}}
";

fn recipe(steps: &str) -> Recipe {
    let head = "name: t\nversion: 1\nmeter: page\nparams: [{name: no, type: bool, default: false}, {name: yes, type: bool, default: true}]\ninputs: [{name: image, type: image}]\noutputs: [{name: alto, type: alto, wire: join.alto}]\nnodes:";
    Recipe::from_yaml(&format!("{head}{steps}")).unwrap()
}

/// The wires that fit this input.
fn fit(r: &Recipe, node: &str, port: &str) -> Vec<String> {
    let all = sources(r, &cat(), node, port).into_iter();
    all.filter(|s| s.fits()).map(|s| s.wire).collect()
}

#[test]
fn the_recipe_of_these_tests_is_a_good_one() {
    check(&recipe(STEPS), &cat()).unwrap();
}

#[test]
fn what_fits_has_the_type_and_makes_no_circle() {
    let r = recipe(STEPS);
    // `alto` and `doc` are one type; `fix` itself and `join`, which come after it, would make a circle
    assert_eq!(fit(&r, "fix", "alto"), ["merge.alto"]);
    assert_eq!(fit(&r, "split", "alto"), ["merge.alto", "fix.alto"]);
    assert_eq!(fit(&r, "read", "image"), ["input.image"]);
    let all = sources(&r, &cat(), "fix", "alto");
    let why = |wire: &str| {
        all.iter()
            .find(|s| s.wire == wire)
            .unwrap()
            .problems
            .clone()
    };
    assert_eq!(why("join.alto"), [CheckError::Cycle]);
    assert_eq!(
        why("layout.regions"),
        [CheckError::TypeMismatch {
            node: "fix".into(),
            port: "alto".into(),
            expected: PortType::Doc,
            found: PortType::Layout
        }]
    );
}

#[test]
fn rules_that_are_not_about_types_count_too() {
    let r = recipe(STEPS);
    // `window` needs a step that runs line by line before it
    assert_eq!(fit(&r, "again", "page"), ["read.page"]);
    assert_eq!(fit(&r, "read", "page"), ["split.page"]);
    // many images are for a list of files only
    let tiles = recipe(&format!(
        "{STEPS}  - {{id: tiles, name: tiles, inputs: {{image: input.image}}, outputs: {{tiles: image}}}}\n"
    ));
    assert_eq!(fit(&tiles, "read", "image"), ["input.image"]);
}

#[test]
fn what_is_wrong_elsewhere_or_was_wrong_here_is_not_blamed_on_a_source() {
    // another step is broken, and this input is wired to the wrong thing now
    let r = recipe(
        &STEPS
            .replace("name: split,", "name: nobody,")
            .replace("alto: merge.alto", "alto: layout.regions"),
    );
    assert_eq!(fit(&r, "fix", "alto"), ["merge.alto"]);
    // or to nothing
    let r = recipe(&STEPS.replace("inputs: {alto: merge.alto}", "inputs: {}"));
    assert_eq!(fit(&r, "fix", "alto"), ["merge.alto"]);
}

/// For every input: a source fits exactly when the recipe with it has nothing wrong that it had not without.
#[test]
fn sources_agree_with_check() {
    let r = recipe(STEPS);
    for n in &r.nodes {
        for port in n.inputs.keys() {
            for s in sources(&r, &cat(), &n.id, port) {
                let mut with = r.clone();
                let node = with.nodes.iter_mut().find(|m| m.id == n.id).unwrap();
                node.inputs.get_mut(port).unwrap().from = s.wire.clone();
                let good = check(&with, &cat()).is_ok();
                assert_eq!(
                    s.problems.is_empty(),
                    good,
                    "{}.{port} from {}",
                    n.id,
                    s.wire
                );
            }
        }
    }
}

#[test]
fn gives_and_turns_by_type() {
    let cat = cat();
    fn names(all: Vec<StepType>) -> Vec<(String, bool)> {
        let of = |s: StepType| (s.name.to_owned(), s.service);
        all.into_iter().map(of).collect()
    }
    let is = |all: &[(&str, bool)]| -> Vec<(String, bool)> {
        all.iter().map(|(n, s)| (n.to_string(), *s)).collect()
    };
    assert_eq!(
        names(gives(&cat, PortType::Layout)),
        is(&[("layout", true)])
    );
    assert_eq!(
        names(gives(&cat, PortType::Doc)),
        is(&[
            ("ask", false),
            ("fix", false),
            ("join", false),
            ("merge", false)
        ])
    );
    let to_page = |from| names(turns(&cat, from, PortType::Alto));
    assert_eq!(
        to_page(PortType::Layout),
        is(&[("ask", false), ("merge", false)])
    );
    assert_eq!(to_page(PortType::Image), is(&[("ask", false)]));
}

#[test]
fn a_step_between_says_where_its_other_inputs_come_from() {
    let (r, cat) = (recipe(STEPS), cat());
    // blocks into `split`: `merge` makes a page of them, and needs lines, which one step gives
    let b = between(&r, &cat, "layout.regions", "split", "alto");
    // `ask` takes blocks too, as a hint
    assert_eq!(
        b.iter().map(|b| b.name).collect::<Vec<_>>(),
        ["ask", "merge"]
    );
    assert_eq!(b[1].output, "alto");
    let want: BTreeMap<_, _> = [
        ("layout".to_string(), feed(Some("layout.regions"), 1, false)),
        ("pero".to_string(), feed(Some("pero.pero"), 1, false)),
    ]
    .into();
    assert_eq!(b[1].inputs, want);
    // two steps give lines: someone has to choose
    let two = recipe(&format!(
        "{STEPS}  - {{id: more, service: pero, path: /p, inputs: {{image: input.image}}, outputs: {{pero: pero_result}}}}\n"
    ));
    let b = between(&two, &cat, "layout.regions", "split", "alto");
    assert_eq!(b[1].inputs["pero"], feed(None, 2, false));
    // no step gives lines: that is another thing to say
    let none = recipe(&STEPS.replace("{id: pero, service: pero, path: /p, inputs: {image: input.image}, outputs: {pero: pero_result}}", "{id: pero, name: list, inputs: {layout: layout.regions}, outputs: {list: json}}"));
    let b = between(&none, &cat, "layout.regions", "split", "alto");
    let merge = b.iter().find(|b| b.name == "merge").unwrap();
    assert_eq!(merge.inputs["pero"], feed(None, 0, false));
    // a step that would close a circle is none
    assert!(between(&r, &cat, "join.alto", "layout", "image").is_empty());
}

#[test]
fn an_unknown_step_or_wire_has_no_answer() {
    let r = recipe(STEPS);
    assert!(sources(&r, &cat(), "nobody", "alto").is_empty());
    assert!(between(&r, &cat(), "nobody.x", "split", "alto").is_empty());
    assert!(between(&r, &cat(), "layout.regions", "split", "nothing").is_empty());
}

#[test]
fn what_is_wrong_elsewhere_hides_nothing_here() {
    // two steps that wait for one another, far from here
    let circle = "  - {id: c1, name: fix, inputs: {alto: c2.alto}, outputs: {alto: doc}}\n  - {id: c2, name: fix, inputs: {alto: c1.alto}, outputs: {alto: doc}}\n";
    let r = recipe(&format!("{STEPS}{circle}"));
    assert_eq!(fit(&r, "fix", "alto"), ["merge.alto", "c1.alto", "c2.alto"]);
    let all = sources(&r, &cat(), "fix", "alto");
    let join = all.iter().find(|s| s.wire == "join.alto").unwrap();
    assert_eq!(join.problems, [CheckError::Cycle]);
    // `window` with no step that runs line by line: no pool fits, though none is better than another
    let r = recipe(&STEPS.replace("name: read, each: line, inputs", "name: read, inputs"));
    assert_eq!(fit(&r, "again", "page"), Vec::<String>::new());
}

/// An input that need not be wired is offered like any other, and left empty without being missed.
#[test]
fn an_input_that_may_stay_unwired_is_offered_and_never_missing() {
    let cat = cat();
    let ask = "  - {id: ask, name: ask, inputs: {page: merge.alto}, outputs: {page: doc}}\n";
    let r = recipe(&format!("{STEPS}{ask}"));
    check(&r, &cat).unwrap();
    assert_eq!(fit(&r, "ask", "image"), ["input.image"]);
    assert_eq!(fit(&r, "ask", "hint"), ["layout.regions"]);
    let all = between(&r, &cat, "merge.alto", "fix", "alto");
    let ask = all.iter().find(|b| b.name == "ask").unwrap();
    // one image would fit, and whether the step is to see it is for a person to say
    assert_eq!(ask.inputs["image"], feed(None, 1, true));
    assert_eq!(ask.inputs["hint"], feed(None, 1, true));
    assert_eq!(ask.inputs["page"].wire.as_deref(), Some("merge.alto"));
    // from an image: it is what the wire carries that is wired
    let turned = between(&r, &cat, "input.image", "fix", "alto");
    let ask = turned.iter().find(|b| b.name == "ask").unwrap();
    assert_eq!(ask.inputs["image"].wire.as_deref(), Some("input.image"));
}

#[test]
fn a_step_between_is_one_that_check_accepts() {
    // `tiles` turns an image into images, many of them, and no input takes many
    let r = recipe(STEPS);
    assert!(between(&r, &cat(), "input.image", "layout", "image").is_empty());
}

/// A small random recipe: steps of the catalogue, wired to anything that stands somewhere, right or wrong.
fn some_recipe(next: &mut impl FnMut(usize) -> usize) -> Recipe {
    let cat = cat();
    let kinds: Vec<(&String, &ServiceSig, bool)> = (cat.services.iter().map(|(n, s)| (n, s, true)))
        .chain(cat.transforms.iter().map(|(n, s)| (n, s, false)))
        .collect();
    let steps: Vec<_> = (0..2 + next(7)).map(|_| kinds[next(kinds.len())]).collect();
    let mut wires = vec!["input.image".to_string(), "nobody.x".to_string()];
    for (i, (_, sig, _)) in steps.iter().enumerate() {
        wires.extend(sig.outputs.keys().map(|p| format!("s{i}.{p}")));
    }
    let mut text = String::from("\n");
    for (i, (name, sig, service)) in steps.iter().enumerate() {
        let mut inputs = vec![];
        for p in sig.inputs.keys() {
            if next(6) > 0 {
                inputs.push(format!("{p}: {}", wires[next(wires.len())]));
            }
        }
        let outputs: Vec<String> = (sig.outputs.iter())
            .map(|(p, t)| {
                format!(
                    "{p}: {}",
                    serde_json::to_value(t).unwrap().as_str().unwrap()
                )
            })
            .collect();
        let kind = if *service {
            format!("service: {name}, path: /p")
        } else {
            format!("name: {name}")
        };
        let more = match (name.as_str(), next(4)) {
            ("read" | "all", 0) => ", each: line",
            ("read" | "all", 1) => ", each: line, window: 1",
            ("read" | "all", 2) => ", window: 1",
            _ => "",
        };
        let when = [
            "",
            "",
            "",
            ", when: '${params.no}'",
            ", when: '${params.yes}'",
        ][next(5)];
        text += &format!(
            "  - {{id: s{i}, {kind}{more}{when}, inputs: {{{}}}, outputs: {{{}}}}}\n",
            inputs.join(", "),
            outputs.join(", ")
        );
    }
    recipe(&text)
}

/// Everything that is wrong with a recipe, as text: what `check` says of it as it is written, and once more with its default settings, which switch steps off.
fn errors(r: &Recipe) -> Vec<String> {
    let said = |r: &Recipe| check(r, &cat()).err().unwrap_or_default();
    let mut all: Vec<String> = said(r).iter().map(|e| format!("{e:?}")).collect();
    match r.resolve_all(&RunParams::default()) {
        Ok(r) => all.extend(said(&r).iter().map(|e| format!("default: {e:?}"))),
        Err(e) => all.extend(e.iter().map(|e| format!("default: {e:?}"))),
    }
    // one type with two names
    for e in &mut all {
        *e = e.replace("Doc", "Alto");
    }
    all.sort();
    all
}

/// On random recipes, most of them wrong somewhere: a source fits only if `check` finds nothing about this input or this step that a good source would not have,
/// and what is offered between brings nothing new but the inputs that are left to choose.
#[test]
fn what_is_offered_is_what_check_accepts() {
    let mut seed = 5u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let n: usize = std::env::var("N").map_or(400, |n| n.parse().unwrap());
    let cat = cat();
    let (mut fits, mut not, mut offers) = (0, 0, 0);
    for _ in 0..n {
        let r = some_recipe(&mut next);
        for at in 0..r.nodes.len() {
            let id = r.nodes[at].id.clone();
            let ports: Vec<String> = r.nodes[at].inputs.keys().cloned().collect();
            for port in ports {
                let mut without = r.clone();
                without.nodes[at].inputs.remove(&port);
                let before = errors(&without);
                for s in sources(&r, &cat, &id, &port) {
                    let mut with = r.clone();
                    with.nodes[at].inputs.get_mut(&port).unwrap().from = s.wire.clone();
                    let new = errors(&with).iter().any(|e| !before.contains(e));
                    // nothing new, so it may fit; if it doesn't, the reason is a rule that was broken before as well
                    if s.fits() {
                        assert!(!new, "{id}.{port} from {}: {:?}", s.wire, errors(&with));
                        fits += 1;
                    } else {
                        let hidden = |e: &CheckError| {
                            matches!(e, CheckError::Cycle | CheckError::PerUnit { .. })
                        };
                        assert!(
                            new || s.problems.iter().all(hidden) && s.by_default.is_empty(),
                            "{id}.{port} from {s:?}"
                        );
                        not += 1;
                    }
                }
                let wire = r.nodes[at].inputs[&port].from.clone();
                for b in between(&r, &cat, &wire, &id, &port) {
                    let kind = if b.service {
                        format!("service: {}, path: /p", b.name)
                    } else {
                        format!("name: {}", b.name)
                    };
                    let sig = if b.service {
                        &cat.services[b.name]
                    } else {
                        &cat.transforms[b.name]
                    };
                    let inputs: Vec<String> = b
                        .inputs
                        .iter()
                        .filter_map(|(p, w)| Some(format!("{p}: {}", w.wire.as_ref()?)))
                        .collect();
                    let outputs: Vec<String> = sig
                        .outputs
                        .iter()
                        .map(|(p, t)| {
                            format!(
                                "{p}: {}",
                                serde_json::to_value(t).unwrap().as_str().unwrap()
                            )
                        })
                        .collect();
                    let new_step = recipe(&format!(
                        "\n  - {{id: new, {kind}, inputs: {{{}}}, outputs: {{{}}}}}\n",
                        inputs.join(", "),
                        outputs.join(", ")
                    ));
                    let mut with = r.clone();
                    with.nodes[at].inputs.get_mut(&port).unwrap().from =
                        format!("new.{}", b.output);
                    with.nodes.extend(new_step.nodes);
                    let before = errors(&r);
                    let left = b
                        .inputs
                        .iter()
                        .filter(|(_, f)| f.wire.is_none() && !f.optional)
                        .count();
                    let new: Vec<String> = errors(&with)
                        .into_iter()
                        .filter(|e| !before.contains(e))
                        .collect();
                    let open = |e: &&String| {
                        let e = e.trim_start_matches("default: ");
                        e.starts_with("UnwiredInput { node: \"new\"")
                    };
                    assert_eq!(
                        new.iter().filter(open).count(),
                        new.len(),
                        "{b:?} between {wire} and {id}.{port}: {new:?}"
                    );
                    let as_written = new.iter().filter(|e| !e.starts_with("default")).count();
                    assert_eq!(as_written, left, "{b:?}: {new:?}");
                    offers += 1;
                }
            }
        }
    }
    println!("{fits} fit, {not} don't, {offers} offered between");
    assert!(
        fits > n && not > n && offers > n / 10,
        "{fits} {not} {offers}"
    );
}

/// A step that is off passes on what it reads under the same name; one that reads nothing of that name has nothing to pass on.
#[test]
fn a_step_that_is_off_by_default_gives_what_it_passes_on() {
    let off = "  - {id: half, name: tiles, when: '${params.no}', inputs: {image: input.image}, outputs: {tiles: image}}
  - {id: lost, name: fix, when: '${params.no}', inputs: {alto: nobody.x}, outputs: {alto: doc}}
  - {id: good, name: fix, when: '${params.no}', inputs: {alto: merge.alto}, outputs: {alto: doc}}\n";
    let mut cat = cat();
    cat.many.clear();
    let r = recipe(&format!("{STEPS}{off}"));
    let by_default = |step: &str, port: &str, wire: &str| {
        let all = sources(&r, &cat, step, port);
        let s = all.into_iter().find(|s| s.wire == wire).unwrap();
        assert_eq!(
            (&s.problems[..], s.fits()),
            (&[][..], s.by_default.is_empty())
        );
        s.by_default
    };
    let none = ParamError::NoBypass {
        node: "half".into(),
        port: "tiles".into(),
    };
    assert_eq!(
        by_default("layout", "image", "half.tiles"),
        [ByDefault::Params(none)]
    );
    let dangling = CheckError::DanglingWire {
        node: "split".into(),
        wire: "nobody.x".into(),
    };
    assert_eq!(
        by_default("split", "alto", "lost.alto"),
        [ByDefault::Check(dangling)]
    );
    assert_eq!(by_default("split", "alto", "good.alto"), []);
    // a step that is off itself: who reads from it gets the wire
    let r = recipe(&STEPS.replace(
        "{id: fix, name: fix,",
        "{id: fix, name: fix, when: '${params.no}',",
    ));
    let all = sources(&r, &cat, "fix", "alto");
    let merge = all.iter().find(|s| s.wire == "merge.alto").unwrap();
    assert!(merge.fits());
}

/// What a step can't do without is told before it is put in.
#[test]
fn a_step_between_names_the_options_it_needs() {
    let mut cat = cat();
    let options = serde_json::json!({"type": "object", "properties": {"name": {"type": "string"}, "k": {"type": "integer"}}, "required": ["name"]});
    cat.options.insert("fix".into(), options);
    let all = between(&recipe(STEPS), &cat, "merge.alto", "split", "alto");
    let needs = |name: &str| &all.iter().find(|b| b.name == name).unwrap().needs;
    assert_eq!(
        (&needs("fix")[..], &needs("ask")[..]),
        (&["name".to_owned()][..], &[][..])
    );
}

/// What a wire calls `input` is the recipe's own, and errors about its outputs name `output`.
#[test]
fn no_step_is_called_input_or_output() {
    for id in ["input", "output"] {
        let r = recipe(&format!(
            "{STEPS}  - {{id: {id}, name: fix, inputs: {{alto: merge.alto}}, outputs: {{alto: doc}}}}\n"
        ));
        let all = check(&r, &cat()).unwrap_err();
        assert!(
            matches!(&all[..], [CheckError::BadText { at, .. }] if *at == format!("node `{id}`, id")),
            "{all:?}"
        );
    }
}

/// Whoever asks can say when it has been long enough, and hears that there may be more.
#[test]
fn what_could_stand_between_ends_when_it_is_told_to() {
    let (r, cat) = (recipe(STEPS), cat());
    let ask = |mut left: usize| {
        between_while(&r, &cat, "layout.regions", "split", "alto", &mut || {
            left = left.wrapping_sub(1);
            left != usize::MAX
        })
    };
    let (all, whole) = ask(9);
    assert_eq!((all.len(), whole), (2, true));
    assert_eq!(all, between(&r, &cat, "layout.regions", "split", "alto"));
    let (some, whole) = ask(1);
    assert_eq!((&some[..], whole), (&all[..1], false));
    assert_eq!(ask(0), (vec![], false));
}

/// By hand, in a release build: `cargo test --release -p archaic-recipes-core --test fits -- --ignored --nocapture`.
#[test]
#[ignore]
fn how_long_many_steps_take() {
    for steps in [40, 200, 500] {
        how_long(steps);
    }
}

fn how_long(steps: usize) {
    let more: String = (0..steps - 8)
        .map(|i| {
            let from = if i == 0 { "again".into() } else { format!("s{}", i - 1) };
            format!("  - {{id: s{i}, name: all, inputs: {{page: {from}.page}}, outputs: {{page: pool}}}}\n")
        })
        .collect();
    let r = recipe(&format!("{STEPS}{more}"));
    let start = std::time::Instant::now();
    let last = format!("s{}", steps - 9);
    let n = sources(&r, &cat(), &last, "page").len();
    let took = start.elapsed();
    let start = std::time::Instant::now();
    let b = between(&r, &cat(), "again.page", &last, "page").len();
    println!(
        "{} steps: {n} sources in {took:?}, {b} between in {:?}",
        r.nodes.len(),
        start.elapsed()
    );
}

/// By hand, in a release build: a real pack has a dozen steps that make a page of a page, and each is tried.
#[test]
#[ignore]
fn how_long_a_dozen_candidates_take() {
    let mut cat = cat();
    for i in 0..12 {
        let page = [("alto", PortType::Doc)];
        cat.transforms.insert(format!("page{i}"), sig(&page, &page));
    }
    let step = |i: usize| {
        let from = if i == 0 {
            "merge".to_owned()
        } else {
            format!("s{}", i - 1)
        };
        format!(
            "  - {{id: s{i}, name: page0, inputs: {{alto: {from}.alto}}, outputs: {{alto: doc}}}}\n"
        )
    };
    let many: String = (0..490).map(step).collect();
    let r = recipe(&format!("{STEPS}{many}"));
    // the last step off: each of the wires is looked at with the default settings
    let off = many.replace(
        "{id: s489, name: page0,",
        "{id: s489, name: page0, when: '${params.no}',",
    );
    let last = recipe(&format!("{STEPS}{off}"));
    let start = std::time::Instant::now();
    let n = sources(&last, &cat, "s489", "alto")
        .iter()
        .filter(|s| s.fits())
        .count();
    println!(
        "{} steps: {n} fit the last, which is off, in {:?}",
        last.nodes.len(),
        start.elapsed()
    );
    for wire in ["merge.alto", "s400.alto"] {
        let start = std::time::Instant::now();
        let n = between(&r, &cat, wire, "s0", "alto").len();
        println!(
            "{} steps: {n} between {wire} and the first in {:?}",
            r.nodes.len(),
            start.elapsed()
        );
    }
}

/// Two inputs of one type: the page that holds lines and the page that holds blocks.
fn pages() -> Catalogue {
    use PortType::{Image, Tsdo};
    let transforms = [
        ("find", sig(&[("image", Image)], &[("page", Tsdo)])),
        (
            "read",
            sig(&[("page", Tsdo), ("image", Image)], &[("page", Tsdo)]),
        ),
        ("blocks", sig(&[("image", Image)], &[("regions", Tsdo)])),
        (
            "put",
            sig(&[("page", Tsdo), ("regions", Tsdo)], &[("page", Tsdo)]),
        ),
        ("end", sig(&[("page", Tsdo)], &[("page", Tsdo)])),
    ];
    Catalogue {
        transforms: transforms.map(|(n, s)| (n.to_string(), s)).into(),
        ..Catalogue::default()
    }
}

fn pages_recipe(steps: &str) -> Recipe {
    let head = "name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: []\nnodes:";
    Recipe::from_yaml(&format!("{head}{steps}")).unwrap()
}

/// What `put` is given when it is put between `wire` and the input `port` of `node`: `(page, regions)`, each the wire it was connected to, or none.
fn put_between(r: &Recipe, wire: &str, node: &str, port: &str) -> (Option<String>, Option<String>) {
    let cat = pages();
    let all = between(r, &cat, wire, node, port);
    let put = all.iter().find(|b| b.name == "put").expect("put fits");
    let of = |p: &str| put.inputs[p].wire.clone();
    (of("page"), of("regions"))
}

const FIND: &str = "
  - {id: find, name: find, inputs: {image: input.image}, outputs: {page: tsdo}}
  - {id: read, name: read, inputs: {page: find.page, image: input.image}, outputs: {page: tsdo}}
  - {id: blocks, name: blocks, inputs: {image: input.image}, outputs: {regions: tsdo}}
";

#[test]
fn an_input_is_taken_by_the_name_of_the_wire_before_the_others_of_its_type() {
    // the blocks go into `regions`, not into `page`, which is the first input of that type; the lines are the one other page there is
    let r = pages_recipe(
        "
  - {id: find, name: find, inputs: {image: input.image}, outputs: {page: tsdo}}
  - {id: blocks, name: blocks, inputs: {image: input.image}, outputs: {regions: tsdo}}
  - {id: end, name: end, inputs: {page: blocks.regions}, outputs: {page: tsdo}}
",
    );
    assert_eq!(
        put_between(&r, "blocks.regions", "end", "page"),
        (Some("find.page".into()), Some("blocks.regions".into()))
    );
}

#[test]
fn what_is_taken_by_the_step_is_no_second_candidate_and_an_older_state_is_none() {
    // the lines are on the wire: the blocks are the one other page there is, by name; `find.page` is the older state of `read.page`
    let r = pages_recipe(&format!(
        "{FIND}  - {{id: end, name: end, inputs: {{page: read.page}}, outputs: {{page: tsdo}}}}\n"
    ));
    assert_eq!(
        put_between(&r, "read.page", "end", "page"),
        (Some("read.page".into()), Some("blocks.regions".into()))
    );
    // the blocks first, then the lines: the same
    let first = pages_recipe(
        "
  - {id: find, name: find, inputs: {image: input.image}, outputs: {page: tsdo}}
  - {id: blocks, name: blocks, inputs: {image: input.image}, outputs: {regions: tsdo}}
  - {id: end, name: end, inputs: {page: find.page}, outputs: {page: tsdo}}
",
    );
    assert_eq!(
        put_between(&first, "find.page", "end", "page"),
        (Some("find.page".into()), Some("blocks.regions".into()))
    );
}

#[test]
fn two_pages_that_do_not_come_from_each_other_stay_open() {
    // `other.page` is not read by `read` and does not read `find.page`: both are candidates for `page`, and nothing is guessed
    let r = pages_recipe(
        "
  - {id: find, name: find, inputs: {image: input.image}, outputs: {page: tsdo}}
  - {id: other, name: find, inputs: {image: input.image}, outputs: {page: tsdo}}
  - {id: blocks, name: blocks, inputs: {image: input.image}, outputs: {regions: tsdo}}
  - {id: end, name: end, inputs: {page: blocks.regions}, outputs: {page: tsdo}}
",
    );
    let cat = pages();
    let all = between(&r, &cat, "blocks.regions", "end", "page");
    let put = all.iter().find(|b| b.name == "put").unwrap();
    // `regions` takes the blocks by its name, and `page` has two honest candidates: it stays open
    assert_eq!(
        put.inputs["regions"].wire.as_deref(),
        Some("blocks.regions")
    );
    assert_eq!(put.inputs["page"].wire, None);
    assert_eq!(put.inputs["page"].fit, 2);
}

#[test]
fn the_blocks_never_land_on_the_page_input() {
    // the wire that a step takes is for the input called as it, also when that input is not the first of the type
    let r = pages_recipe(&format!(
        "{FIND}  - {{id: end, name: end, inputs: {{page: blocks.regions}}, outputs: {{page: tsdo}}}}\n"
    ));
    let cat = pages();
    let all = between(&r, &cat, "blocks.regions", "end", "page");
    let put = all.iter().find(|b| b.name == "put").unwrap();
    assert_eq!(
        put.inputs["regions"].wire.as_deref(),
        Some("blocks.regions")
    );
    assert_ne!(put.inputs["page"].wire.as_deref(), Some("blocks.regions"));
}

#[test]
fn one_wire_may_be_read_by_two_inputs_when_it_is_all_there_is() {
    // `put` has two inputs of one type and the page is the only one there is: a wire called as the other input stays a candidate
    let r = pages_recipe(
        "
  - {id: find, name: find, inputs: {image: input.image}, outputs: {page: tsdo}}
",
    );
    let p = archaic_recipes_core::fits::pick(&r, "regions", vec!["find.page".into()], &["page"]);
    assert_eq!(p.wire.as_deref(), Some("find.page"));
}

#[test]
fn only_a_page_document_has_older_states() {
    // `half` takes an image and gives an image: not a newer state of it, so an input that reads an image is not given the processed one
    let head = "name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: []\nnodes:";
    let r = Recipe::from_yaml(&format!(
        "{head}
  - {{id: a, name: half, inputs: {{image: input.image}}, outputs: {{image: image}}}}
  - {{id: b, name: half, inputs: {{image: a.image}}, outputs: {{image: image}}}}
  - {{id: c, name: look, inputs: {{image: b.image}}, outputs: {{image: image}}}}
"
    ))
    .unwrap();
    let pick = |wires: &[&str]| {
        archaic_recipes_core::fits::pick(
            &r,
            "image",
            wires.iter().map(|w| w.to_string()).collect(),
            &[],
        )
    };
    let p = pick(&["a.image", "b.image"]);
    assert_eq!((p.wire, p.fit), (None, 2));
}
