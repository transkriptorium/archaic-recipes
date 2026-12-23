//! What fits where, as `check` says it.
use archaic_recipes_core::fits::{StepType, between, gives, sources, turns};
use archaic_recipes_core::{Catalogue, CheckError, PortType, Recipe, ServiceSig, check};
use std::collections::BTreeMap;

fn sig(i: &[(&str, PortType)], o: &[(&str, PortType)]) -> ServiceSig {
    let m = |p: &[(&str, PortType)]| p.iter().map(|(n, t)| (n.to_string(), *t)).collect();
    ServiceSig {
        inputs: m(i),
        outputs: m(o),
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
    ];
    Catalogue {
        services: services.map(|(n, s)| (n.to_string(), s)).into(),
        transforms: transforms.map(|(n, s)| (n.to_string(), s)).into(),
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
    let head = "name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: [{name: alto, type: alto, wire: join.alto}]\nnodes:";
    Recipe::from_yaml(&format!("{head}{steps}")).unwrap()
}

/// The wires that fit this input.
fn fit(r: &Recipe, node: &str, port: &str) -> Vec<String> {
    let all = sources(r, &cat(), node, port).into_iter();
    all.filter(|s| s.problems.is_empty())
        .map(|s| s.wire)
        .collect()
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
        is(&[("fix", false), ("join", false), ("merge", false)])
    );
    let to_page = |from| names(turns(&cat, from, PortType::Alto));
    assert_eq!(to_page(PortType::Layout), is(&[("merge", false)]));
    assert_eq!(to_page(PortType::Image), is(&[]));
}

#[test]
fn a_step_between_says_where_its_other_inputs_come_from() {
    let (r, cat) = (recipe(STEPS), cat());
    // blocks into `split`: `merge` makes a page of them, and needs lines, which one step gives
    let b = between(&r, &cat, "layout.regions", "split", "alto");
    assert_eq!(b.len(), 1);
    assert_eq!((b[0].name, &b[0].output[..]), ("merge", "alto"));
    let want: BTreeMap<_, _> = [
        ("layout".to_string(), Some("layout.regions".to_string())),
        ("pero".to_string(), Some("pero.pero".to_string())),
    ]
    .into();
    assert_eq!(b[0].inputs, want);
    // two steps give lines: someone has to choose
    let two = recipe(&format!(
        "{STEPS}  - {{id: more, service: pero, path: /p, inputs: {{image: input.image}}, outputs: {{pero: pero_result}}}}\n"
    ));
    let b = between(&two, &cat, "layout.regions", "split", "alto");
    assert_eq!(b[0].inputs["pero"], None);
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

/// By hand, in a release build: `cargo test --release -p archaic-recipes-core --test fits -- --ignored --nocapture`.
#[test]
#[ignore]
fn how_long_forty_steps_take() {
    let more: String = (0..32)
        .map(|i| {
            let from = if i == 0 { "again".into() } else { format!("s{}", i - 1) };
            format!("  - {{id: s{i}, name: all, inputs: {{page: {from}.page}}, outputs: {{page: pool}}}}\n")
        })
        .collect();
    let r = recipe(&format!("{STEPS}{more}"));
    let start = std::time::Instant::now();
    let n = sources(&r, &cat(), "s31", "page").len();
    println!(
        "{n} sources of {} steps in {:?}",
        r.nodes.len(),
        start.elapsed()
    );
}
