//! `Recipe::given`: an output that comes from outside, the step left out, and what only fed it.
use archaic_recipes_core::{Catalogue, GivenError, PortType, Recipe, ServiceSig, check};

/// A small drawing, with invented steps: `cut` finds pieces in the image, `read` reads them, `tidy` tidies, and `stamp` makes a second output that nothing else reads.
const DRAWING: &str = "name: demo\nversion: 1\nmeter: page\n\
inputs: [{name: image, type: image}]\n\
outputs: [{name: result, type: tsdo, wire: tidy.page}]\n\
nodes:\n\
- {id: cut, name: demo.cut, inputs: {image: input.image}, outputs: {page: tsdo}, gives: [pieces]}\n\
- {id: read, name: demo.read, inputs: {page: cut.page}, outputs: {page: tsdo}, gives: [reading], needs: [pieces]}\n\
- {id: tidy, name: demo.tidy, inputs: {page: read.page}, outputs: {page: tsdo}}\n\
- {id: stamp, name: demo.stamp, inputs: {image: input.image}, outputs: {note: json}}\n";

fn recipe(text: &str) -> Recipe {
    Recipe::from_yaml(text).unwrap()
}

fn catalogue() -> Catalogue {
    let sig = |i: &[(&str, PortType)], o: &[(&str, PortType)]| ServiceSig {
        inputs: i.iter().map(|(n, t)| ((*n).to_owned(), *t)).collect(),
        outputs: o.iter().map(|(n, t)| ((*n).to_owned(), *t)).collect(),
    };
    let mut c = Catalogue::default();
    c.transforms.insert(
        "demo.cut".into(),
        sig(&[("image", PortType::Image)], &[("page", PortType::Tsdo)]),
    );
    c.transforms.insert(
        "demo.read".into(),
        sig(&[("page", PortType::Tsdo)], &[("page", PortType::Tsdo)]),
    );
    c.transforms.insert(
        "demo.tidy".into(),
        sig(&[("page", PortType::Tsdo)], &[("page", PortType::Tsdo)]),
    );
    c.transforms.insert(
        "demo.stamp".into(),
        sig(&[("image", PortType::Image)], &[("note", PortType::Json)]),
    );
    c
}

fn ids(r: &Recipe) -> Vec<&str> {
    r.nodes.iter().map(|n| n.id.as_str()).collect()
}

fn from_of<'a>(r: &'a Recipe, node: &str, port: &str) -> &'a str {
    &r.nodes.iter().find(|n| n.id == node).unwrap().inputs[port].from
}

#[test]
fn what_a_step_gives_and_needs_is_carried_and_a_recipe_without_them_is_as_before() {
    let r = recipe(DRAWING);
    assert_eq!(r.nodes[0].gives, ["pieces"]);
    assert_eq!(r.nodes[1].needs, ["pieces"]);
    assert!(check(&r, &catalogue()).is_ok());
    // a recipe that says nothing of them writes nothing of them, and nothing given is the recipe itself
    let plain = recipe(
        &DRAWING
            .replace(", gives: [pieces]", "")
            .replace(", gives: [reading], needs: [pieces]", ""),
    );
    let text = serde_yaml::to_string(&plain).unwrap();
    assert!(!text.contains("gives") && !text.contains("needs"));
    assert_eq!(plain.given(&[]).unwrap(), plain);
    assert_eq!(
        serde_yaml::to_string(&plain.given(&[]).unwrap()).unwrap(),
        text
    );
    assert_eq!(r.given(&[]).unwrap(), r);
}

#[test]
fn a_word_that_is_not_a_word_is_refused() {
    let r = recipe(&DRAWING.replace("gives: [pieces]", "gives: [Pieces]"));
    let e = check(&r, &catalogue()).unwrap_err();
    assert!(
        e.iter().any(|e| format!("{e:?}").contains("Pieces")
            && format!("{e:?}").contains("node `cut`, gives")),
        "{e:?}"
    );
}

#[test]
fn a_given_output_is_an_input_that_its_readers_read_and_its_step_is_gone() {
    let g = recipe(DRAWING).given(&[("cut", "page")]).unwrap();
    assert_eq!(ids(&g), ["read", "tidy", "stamp"]);
    assert_eq!(from_of(&g, "read", "page"), "input.given.cut.page");
    let d = g
        .inputs
        .iter()
        .find(|d| d.name == "given.cut.page")
        .unwrap();
    assert_eq!(d.ty, PortType::Tsdo);
    assert!(
        g.inputs.iter().any(|d| d.name == "image"),
        "the other inputs stay"
    );
    // the step that fed nothing but it is not touched, and `stamp` (nobody reads it, it fed nobody) stays
    assert!(
        check(&g, &catalogue()).is_ok(),
        "{:?}",
        check(&g, &catalogue())
    );
}

#[test]
fn what_only_fed_a_given_step_goes_with_it_and_what_else_is_read_stays() {
    let g = recipe(DRAWING).given(&[("read", "page")]).unwrap();
    assert_eq!(ids(&g), ["tidy", "stamp"], "cut fed only read");
    assert_eq!(from_of(&g, "tidy", "page"), "input.given.read.page");
    // the recipe's output can be given too: then every step that made it is gone, and `stamp`, which fed nothing, stays as it was
    let all = recipe(DRAWING).given(&[("tidy", "page")]).unwrap();
    assert_eq!(ids(&all), ["stamp"]);
    assert_eq!(
        all.outputs[0].wire.as_ref().unwrap().from,
        "input.given.tidy.page"
    );
    // a feeder that another step still reads stays
    let shared = recipe(&DRAWING.replace("outputs: [{name: result, type: tsdo, wire: tidy.page}]", "outputs: [{name: result, type: tsdo, wire: tidy.page}, {name: early, type: tsdo, wire: cut.page}]"));
    let g = shared.given(&[("read", "page")]).unwrap();
    assert_eq!(ids(&g), ["cut", "tidy", "stamp"]);
}

#[test]
fn two_given_outputs_and_two_feeders() {
    let r = recipe(
        "name: two\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: [{name: result, type: tsdo, wire: join.page}]\nnodes:\n\
         - {id: a, name: demo.cut, inputs: {image: input.image}, outputs: {page: tsdo}}\n\
         - {id: b, name: demo.cut, inputs: {image: input.image}, outputs: {page: tsdo}}\n\
         - {id: join, name: demo.join, inputs: {first: a.page, second: b.page}, outputs: {page: tsdo}}\n",
    );
    let g = r.given(&[("a", "page"), ("b", "page")]).unwrap();
    assert_eq!(ids(&g), ["join"]);
    assert_eq!(
        (from_of(&g, "join", "first"), from_of(&g, "join", "second")),
        ("input.given.a.page", "input.given.b.page")
    );
    let only_join = r.given(&[("join", "page")]).unwrap();
    assert!(only_join.nodes.is_empty());
    // given twice is given once
    assert_eq!(
        r.given(&[("a", "page"), ("a", "page")]).unwrap(),
        r.given(&[("a", "page")]).unwrap()
    );
}

#[test]
fn what_cannot_be_given_is_refused_with_its_name() {
    let r = recipe(DRAWING);
    assert_eq!(
        r.given(&[("nothing", "page")]).unwrap_err(),
        GivenError::UnknownNode("nothing".into())
    );
    assert_eq!(
        r.given(&[("cut", "other")]).unwrap_err(),
        GivenError::UnknownPort {
            node: "cut".into(),
            port: "other".into()
        }
    );
    assert!(
        r.given(&[("nothing", "page")])
            .unwrap_err()
            .to_string()
            .contains("nothing")
    );
    // a pool of lines between steps is no input
    let pool = recipe(
        "name: p\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: [{name: r, type: tsdo, wire: b.page}]\nnodes:\n\
         - {id: a, name: x.a, inputs: {image: input.image}, outputs: {page: pool}}\n\
         - {id: b, name: x.b, inputs: {page: a.page}, outputs: {page: tsdo}}\n",
    );
    assert_eq!(
        pool.given(&[("a", "page")]).unwrap_err(),
        GivenError::WrongType {
            node: "a".into(),
            port: "page".into()
        }
    );
    // a step that stays and still reads another output of the step: it would have to run
    let two = recipe(
        "name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: [{name: r, type: tsdo, wire: b.page}]\nnodes:\n\
         - {id: a, name: x.a, inputs: {image: input.image}, outputs: {page: tsdo, note: json}}\n\
         - {id: b, name: x.b, inputs: {page: a.page, note: a.note}, outputs: {page: tsdo}}\n",
    );
    assert_eq!(
        two.given(&[("a", "page")]).unwrap_err(),
        GivenError::StillRead {
            node: "a".into(),
            port: "note".into()
        }
    );
    assert!(
        two.given(&[("a", "page"), ("a", "note")])
            .unwrap()
            .nodes
            .len()
            == 1
    );
}

#[test]
fn a_composed_recipes_steps_are_given_by_their_ids() {
    // the ids of the steps of an inner recipe are `<step>--<inner id>`, which is what `given` takes
    let inner = "name: inner\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: [{name: page, type: tsdo, wire: look.page}]\nnodes:\n\
         - {id: find, name: demo.cut, inputs: {image: input.image}, outputs: {page: tsdo}}\n\
         - {id: look, name: demo.read, inputs: {page: find.page}, outputs: {page: tsdo}}\n";
    let outer = "name: outer\nversion: 1\nmeter: page\ninputs: [{name: pages, type: image}]\noutputs: [{name: result, type: tsdo, wire: tidy.page}]\nnodes:\n\
         - {id: read, recipe: inner, version: 1, inputs: {image: input.pages}, outputs: {page: tsdo}}\n\
         - {id: tidy, name: demo.tidy, inputs: {page: read.page}, outputs: {page: tsdo}}\n";
    let (flat, _) = recipe(outer)
        .compose(&Default::default(), &|n, v| {
            (n == "inner" && v == 1).then(|| recipe(inner))
        })
        .unwrap();
    assert_eq!(ids(&flat), ["read--find", "read--look", "tidy"]);
    let g = flat.given(&[("read--find", "page")]).unwrap();
    assert_eq!(ids(&g), ["read--look", "tidy"]);
    assert_eq!(
        from_of(&g, "read--look", "page"),
        "input.given.read--find.page"
    );
}
