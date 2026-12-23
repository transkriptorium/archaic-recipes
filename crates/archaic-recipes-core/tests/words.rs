//! The words a recipe has for people: they are carried and checked, and change nothing else.
use archaic_recipes_core::*;

const WORDS: &str = r#"
name: cut-lines
version: 1
title: Lines of a page
doc: {en: "Cuts the lines out.", es: "Recorta las líneas."}
meter: page
stages:
  - {id: find, title: {en: Find, es: Encontrar}}
  - {id: save, title: Save, doc: {fr: "Écrit le résultat.", de: "Schreibt das Ergebnis."}}
params:
  - {name: pad, type: int, default: 4, title: {en: Margin}, doc: "Pixels around ${params.mode} a line."}
  - {name: mode, type: enum, default: plain, values: [plain, fine], doc: {en: How, es: "Cómo"}, value_titles: {fine: {en: Fine, es: Fino}, plain: Plain}}
inputs: [{name: image, type: image}]
outputs: [{name: alto, type: alto, wire: b.alto}]
nodes:
  - {id: b, name: my.save, stage: save, title: "Write ${params.pad}", inputs: {text: a.text}, outputs: {alto: alto}}
  - {id: a, name: my.find, stage: find, title: {en: Find, es: Encontrar}, doc: {en: "Uses ${params.pad}."}, params: {pad: "${params.pad}"}, inputs: {image: input.image}, outputs: {text: text}}
"#;

/// The same recipe without a word.
const BARE: &str = r#"
name: cut-lines
version: 1
meter: page
params:
  - {name: pad, type: int, default: 4}
  - {name: mode, type: enum, default: plain, values: [plain, fine]}
inputs: [{name: image, type: image}]
outputs: [{name: alto, type: alto, wire: b.alto}]
nodes:
  - {id: b, name: my.save, inputs: {text: a.text}, outputs: {alto: alto}}
  - {id: a, name: my.find, params: {pad: "${params.pad}"}, inputs: {image: input.image}, outputs: {text: text}}
"#;

fn cat() -> Catalogue {
    let mut c = Catalogue::default();
    let sig = |i: (&str, PortType), o: (&str, PortType)| ServiceSig {
        inputs: [(i.0.to_string(), i.1)].into(),
        outputs: [(o.0.to_string(), o.1)].into(),
    };
    let text = ("text", PortType::Text);
    let find = sig(("image", PortType::Image), text);
    c.transforms.insert("my.find".into(), find);
    let save = sig(text, ("alto", PortType::Alto));
    c.transforms.insert("my.save".into(), save);
    c
}

fn recipe(y: &str) -> Recipe {
    Recipe::from_yaml(y).unwrap()
}

/// The one error of the recipe with `from` replaced by `to`.
fn error(from: &str, to: &str) -> CheckError {
    assert!(WORDS.contains(from), "{from}");
    let mut e = check(&recipe(&WORDS.replacen(from, to, 1)), &cat()).unwrap_err();
    assert_eq!(e.len(), 1, "{e:?}");
    e.remove(0)
}

#[test]
fn a_text_is_found_in_the_language_asked_for_or_the_next_best() {
    let r = recipe(WORDS);
    let title = r.title.as_ref().unwrap();
    assert_eq!(
        (title.get("es"), title.get("xx")),
        ("Lines of a page", "Lines of a page")
    );
    let doc = r.doc.as_ref().unwrap();
    assert_eq!(
        (doc.get("es"), doc.get("en"), doc.get("fr")),
        (
            "Recorta las líneas.",
            "Cuts the lines out.",
            "Cuts the lines out."
        )
    );
    // no English: the first as written, not in the alphabet
    let doc = r.stages[1].doc.as_ref().unwrap();
    assert_eq!(
        (doc.get("de"), doc.get("es")),
        ("Schreibt das Ergebnis.", "Écrit le résultat.")
    );
    assert_eq!(r.params()[1].value_titles["fine"].get("es"), "Fino");
    assert_eq!(
        r.params()[0].doc.get("es"),
        "Pixels around ${params.mode} a line."
    );
}

#[test]
fn texts_come_back_as_written() {
    let r = recipe(WORDS);
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["title"], "Lines of a page");
    assert_eq!(
        v["doc"],
        serde_json::json!({"en": "Cuts the lines out.", "es": "Recorta las líneas."})
    );
    assert_eq!(
        v["stages"][0],
        serde_json::json!({"id": "find", "title": {"en": "Find", "es": "Encontrar"}})
    );
    assert_eq!(
        (&v["nodes"][0]["stage"], &v["nodes"][0]["title"]),
        (&"save".into(), &"Write ${params.pad}".into())
    );
    assert_eq!(v["params"][1]["value_titles"]["plain"], "Plain");
    // the order of the languages too
    let text = serde_json::to_string(&r).unwrap();
    assert!(
        text.contains(r#""doc":{"fr":"Écrit le résultat.","de":"#),
        "{text}"
    );
    assert_eq!(serde_json::from_str::<Recipe>(&text).unwrap(), r);
    assert_eq!(recipe(&serde_yaml::to_string(&r).unwrap()), r);
}

/// Recorded on 0.10.0: hosts compare recipes by this text.
#[test]
fn a_recipe_without_words_serialises_as_before() {
    assert_eq!(
        serde_json::to_string(&recipe(BARE)).unwrap(),
        r#"{"name":"cut-lines","version":1,"standalone":false,"meter":"page","inputs":[{"name":"image","type":"image","wire":null}],"outputs":[{"name":"alto","type":"alto","wire":"b.alto"}],"nodes":[{"id":"b","name":"my.save","inputs":{"text":"a.text"},"outputs":{"alto":"alto"},"concurrency":1,"retries":0,"timeout_secs":null,"params":null},{"id":"a","name":"my.find","inputs":{"image":"input.image"},"outputs":{"text":"text"},"concurrency":1,"retries":0,"timeout_secs":null,"params":{"pad":"${params.pad}"}}],"params":[{"name":"pad","type":"int","default":4,"doc":""},{"name":"mode","type":"enum","default":"plain","values":["plain","fine"],"doc":""}]}"#
    );
}

#[test]
fn words_change_neither_the_run_nor_themselves() {
    let run = RunParams::default().set("pad", 9);
    let (words, bare) = (recipe(WORDS), recipe(BARE));
    let resolved = words.resolve(&run).unwrap();
    // `${params.x}` in a text is text
    let texts = |r: &Recipe| {
        let nodes = r
            .nodes
            .iter()
            .map(|n| (n.title.clone(), n.doc.clone(), n.stage.clone()));
        (
            r.title.clone(),
            r.doc.clone(),
            r.stages.clone(),
            r.params.clone(),
            nodes.collect::<Vec<_>>(),
        )
    };
    assert_eq!(texts(&resolved), texts(&words));
    let find = |r: &Recipe| r.nodes.iter().find(|n| n.id == "a").unwrap().params.clone();
    assert_eq!(find(&resolved), serde_json::json!({"pad": 9}));
    // the plans are the same but for the words
    let plan = |r: &Recipe| {
        let mut p = check(r, &cat()).unwrap();
        for n in &mut p.nodes {
            (n.title, n.doc, n.stage) = (None, None, None);
        }
        (p.nodes, p.outputs)
    };
    assert_eq!(plan(&resolved), plan(&bare.resolve(&run).unwrap()));
    assert!(check(&words, &cat()).is_ok());
}

#[test]
fn a_bad_text_is_an_error_that_says_where() {
    for (from, to, at, why) in [
        ("title: Lines of a page", "title: ''", "title", "empty"),
        ("title: Lines of a page", "title: '  '", "title", "empty"),
        (
            "title: Lines of a page",
            "title: {}",
            "title",
            "no language",
        ),
        ("es: \"Recorta las líneas.\"", "es: ''", "doc", "`es`"),
        (
            "title: {en: Find, es: Encontrar}}",
            "title: {english: Find}}",
            "stage `find`, title",
            "`english`",
        ),
        (
            "title: {en: Find, es: Encontrar}}",
            "title: {EN: Find}}",
            "stage `find`, title",
            "`EN`",
        ),
        (
            "de: \"Schreibt das Ergebnis.\"",
            "de_DE: x",
            "stage `save`, doc",
            "`de_DE`",
        ),
        (
            "title: \"Write ${params.pad}\"",
            "title: ''",
            "node `b`, title",
            "empty",
        ),
        (
            "doc: {en: \"Uses ${params.pad}.\"}",
            "doc: {}",
            "node `a`, doc",
            "no language",
        ),
        (
            "title: {en: Margin}",
            "title: {e: Margin}",
            "param `pad`, title",
            "`e`",
        ),
        (
            "doc: {en: How, es: \"Cómo\"}",
            "doc: {en: ''}",
            "param `mode`, doc",
            "`en`",
        ),
        (
            "plain: Plain",
            "plain: ''",
            "param `mode`, title of `plain`",
            "empty",
        ),
    ] {
        match error(from, to) {
            CheckError::BadText { at: a, why: w } => {
                assert!(a == at && w.contains(why), "{a}: {w}")
            }
            e => panic!("{e:?}"),
        }
    }
    for code in ["es", "ast", "pt-BR", "es-419", "zh-Hant"] {
        let y = WORDS.replacen(
            "title: Lines of a page",
            &format!("title: {{{code}: x}}"),
            1,
        );
        assert!(check(&recipe(&y), &cat()).is_ok(), "{code}");
    }
    // as before 0.11.0, and what an absent one is
    let y = WORDS.replacen(
        "doc: \"Pixels around ${params.mode} a line.\"",
        "doc: ''",
        1,
    );
    assert!(check(&recipe(&y), &cat()).is_ok());
    assert!(Recipe::from_yaml(&WORDS.replacen("title: Lines of a page", "title: [a]", 1)).is_err());
}

#[test]
fn stages_and_values_must_be_declared() {
    let unknown = CheckError::UnknownStage {
        node: "b".into(),
        stage: "sav".into(),
    };
    assert_eq!(error("stage: save", "stage: sav"), unknown);
    let y = WORDS
        .replacen("id: save", "id: find", 1)
        .replacen("stage: save", "stage: find", 1);
    assert_eq!(
        check(&recipe(&y), &cat()).unwrap_err(),
        [CheckError::DuplicateStage("find".into())]
    );
    let value = |param: &str, value: &str| CheckError::UnknownValue {
        param: param.into(),
        value: value.into(),
    };
    assert_eq!(
        error("value_titles: {fine:", "value_titles: {finer:"),
        value("mode", "finer")
    );
    assert_eq!(
        error("title: {en: Margin}", "value_titles: {'4': Four}"),
        value("pad", "4")
    );
    // a stage whose steps are all switched off, or that has none yet, is no error
    let y = WORDS.replacen("stage: save, ", "", 1);
    assert!(check(&recipe(&y), &cat()).is_ok());
}

const WHEN: &str = r#"
name: t
version: 1
meter: page
params:
  - {name: guard, type: bool, default: false}
  - {name: mode, type: enum, default: plain, values: [plain, fine, both]}
  - {name: least, type: float, default: 0.3, min: 0, max: 1, when: "${params.guard}"}
  - {name: pad, type: int, default: 4, when: ["${params.guard}", {any: [{eq: ["${params.mode}", fine]}, {eq: ["${params.mode}", both]}]}]}
  - {name: other, type: int, default: 1, when: {ne: ["${params.mode}", plain]}}
nodes:
  - {id: n, name: my.find, when: {ne: ["${params.mode}", plain]}, params: {least: "${params.least}"}}
"#;

/// `when` on a parameter only says when it counts: it can be set all the same, and the run is the same.
#[test]
fn a_parameter_says_when_it_counts() {
    let r = recipe(WHEN);
    let active = |run: RunParams| {
        let values = r.values(&run).unwrap();
        let params = r.params().iter().filter(|p| p.active(&values).unwrap());
        let names: Vec<_> = params.map(|p| p.name.as_str()).collect();
        (names.join(" "), r.nodes[0].active(&values).unwrap())
    };
    let run = RunParams::default;
    assert_eq!(active(run()), ("guard mode".into(), false));
    assert_eq!(
        active(run().set("guard", true)),
        ("guard mode least".into(), false)
    );
    assert_eq!(
        active(run().set("mode", "both")),
        ("guard mode other".into(), true)
    );
    assert_eq!(
        active(run().set("mode", "fine").set("guard", true)),
        ("guard mode least pad other".into(), true)
    );
    assert!(r.values(&run().set("least", 2.0)).is_err());

    // set though it does not count, and the resolved recipe keeps the statement as it is written
    let given = run().set("least", 0.9).set("mode", "fine");
    let resolved = r.resolve(&given).unwrap();
    assert_eq!(resolved.nodes[0].params["least"], 0.9);
    assert_eq!(resolved.params, r.params);
    // a step is active just when `resolve` keeps it
    assert!(r.resolve(&run()).unwrap().nodes.is_empty());
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["params"][2]["when"], "${params.guard}");
    assert!(v["params"][0].get("when").is_none());
}

#[test]
fn a_parameters_when_must_make_sense() {
    let base = WHEN.split("nodes:").next().unwrap().to_string() + "nodes: []\n";
    assert!(check(&recipe(&base), &cat()).is_ok());
    for (when, says) in [
        ("\"${params.gard}\"", "`gard`"),
        ("{eq: [\"${params.least}\", 1]}", "itself"),
        (
            "[\"${params.guard}\", {any: [{eq: [\"${params.least}\", 1]}]}]",
            "itself",
        ),
        ("\"${params.mode}\"", "boolean"),
        ("{gt: [\"${params.pad}\", 1]}", "boolean"),
        ("\"not ${params.guard}\"", "whole value"),
        // wrong only in a part that the default values do not reach
        ("[\"${params.guard}\", {eq: [1]}]", "boolean"),
        ("{any: [{eq: [1, 1]}, 7]}", "boolean"),
    ] {
        let y = base.replacen("when: \"${params.guard}\"", &format!("when: {when}"), 1);
        match check(&recipe(&y), &cat()).unwrap_err().as_slice() {
            [CheckError::BadParamWhen { param, why }] => {
                assert!(param == "least" && why.contains(says), "{when}: {why}")
            }
            e => panic!("{when}: {e:?}"),
        }
    }
}

/// What 0.10.0 read as a parameter's `doc` still loads, for every text.
#[test]
fn a_bare_scalar_is_a_text() {
    let doc = |y: &str| {
        recipe(&format!("name: t\nversion: 1\nmeter: page\nnodes: []\nparams:\n  - {{name: p, type: int, default: 1, doc: {y}}}\n")).params[0].doc.clone()
    };
    for (y, text) in [
        ("", ""),
        ("~", ""),
        ("1836", "1836"),
        ("-3", "-3"),
        ("true", "true"),
        ("{en: 1836, es: }", "1836"),
    ] {
        assert_eq!(doc(y).get("en"), text, "{y}");
    }
    let r = recipe("name: t\nversion: 1\nmeter: page\nnodes: []\ntitle: 1836\ndoc:\n");
    assert_eq!((r.title.unwrap().get("en"), r.doc), ("1836", None));
}

#[test]
fn a_text_of_the_wrong_kind_is_named() {
    for (from, to, at) in [
        ("title: Lines of a page", "title: [a]", "title"),
        (
            "doc: {en: \"Cuts the lines out.\", es: \"Recorta las líneas.\"}",
            "doc: {en: {a: b}}",
            "doc",
        ),
        (
            "title: {en: Find, es: Encontrar}}",
            "title: [a]}",
            "stage `find`, title",
        ),
        (
            "doc: {fr: \"Écrit le résultat.\", de: \"Schreibt das Ergebnis.\"}",
            "doc: {fr: [a]}",
            "stage `save`, doc",
        ),
        (
            "title: {en: Margin}",
            "title: {en: [a]}",
            "param `pad`, title",
        ),
        (
            "doc: {en: How, es: \"Cómo\"}",
            "doc: [How]",
            "param `mode`, doc",
        ),
        (
            "plain: Plain",
            "plain: [a]",
            "param `mode`, title of `plain`",
        ),
        (
            "title: \"Write ${params.pad}\"",
            "title: {en: {x: y}}",
            "node `b`, title",
        ),
        (
            "doc: {en: \"Uses ${params.pad}.\"}",
            "doc: []",
            "node `a`, doc",
        ),
    ] {
        assert!(WORDS.contains(from), "{from}");
        let e = Recipe::from_yaml(&WORDS.replacen(from, to, 1))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains(&format!("{at}: ")) && e.contains("text"),
            "{to}: {e}"
        );
        assert!(!e.contains("untagged"), "{e}");
    }
    let twice = WORDS.replacen("doc: {en: How, es: \"Cómo\"}", "doc: {en: How, en: Why}", 1);
    let e = Recipe::from_yaml(&twice).unwrap_err().to_string();
    assert!(
        e.contains("params[1].doc") && e.contains("`en` is there twice"),
        "{e}"
    );
    // any other mistake reads as before
    let e = Recipe::from_yaml(&WORDS.replacen("version: 1", "version: one", 1)).unwrap_err();
    assert!(e.to_string().contains("version"), "{e}");
}

#[test]
fn a_text_has_a_limit_and_no_hidden_characters() {
    let title = |t: &str| {
        let mut r = recipe(WORDS);
        r.title = Some(Text::Plain(t.into()));
        check(&r, &cat()).err()
    };
    let doc = |t: Text| {
        let mut r = recipe(WORDS);
        r.nodes[0].doc = Some(t);
        check(&r, &cat()).err()
    };
    let bad = |e: Option<Vec<CheckError>>, says: &str| match e.expect(says).as_slice() {
        [CheckError::BadText { why, .. }] => assert!(why.contains(says), "{why}"),
        e => panic!("{e:?}"),
    };
    assert!(title(&"ñ".repeat(200)).is_none() && doc(Text::Plain("ñ".repeat(2000))).is_none());
    bad(title(&"ñ".repeat(201)), "200");
    bad(doc(Text::Plain("a".repeat(2001))), "2000");
    let languages = |n: u8| {
        Text::Languages(
            (0..n)
                .map(|i| (format!("a{}", (b'a' + i) as char), "x".to_string()))
                .collect(),
        )
    };
    assert!(doc(languages(20)).is_none());
    bad(doc(languages(21)), "20 languages");
    assert!(doc(Text::Plain("a\n\tb".into())).is_none());
    for c in [
        '\0', '\u{1b}', '\r', '\u{85}', '\u{202e}', '\u{2066}', '\u{200f}', '\u{61c}',
    ] {
        bad(
            doc(Text::Plain(format!("a{c}b"))),
            &format!("U+{:04X}", c as u32),
        );
    }
}

#[test]
fn many_parameters_are_checked_quickly() {
    let one = |i: usize| {
        format!(
            "  - {{name: p{i}, type: bool, default: true, when: \"${{params.p{}}}\"}}\n",
            (i + 1) % 4000
        )
    };
    let params: String = (0..4000).map(one).collect();
    let r = recipe(&format!(
        "name: t\nversion: 1\nmeter: page\nnodes: []\nparams:\n{params}"
    ));
    let t = std::time::Instant::now();
    assert!(check(&r, &cat()).is_ok());
    assert!(t.elapsed().as_millis() < 500, "{:?}", t.elapsed());
}

/// What a recipe says of its services' models and of its types is carried and checked; the engine's own words fill the rest.
#[test]
fn a_recipe_says_which_models_its_services_run_and_what_its_types_are() {
    let more = r#"
service_models:
  layout:
    - {model: finder, licence: Apache-2.0, doc: {en: "Finds the lines.", es: "Encuentra las líneas."}}
    - {title: Standard reader, when: {eq: ["${params.mode}", plain]}}
types:
  alto: {title: Page file, doc: What you get., fields: [{name: TextLine, doc: One line}]}
"#;
    let y = (WORDS.to_string() + more).replace("name: my.find,", "name: my.find, uses: [layout],");
    let r = recipe(&y);
    assert!(check(&r, &cat()).is_ok());
    let running = |run: RunParams| {
        let values = r.values(&run).unwrap();
        let models = r.service_models["layout"].iter();
        models.filter(|m| m.active(&values).unwrap()).count()
    };
    assert_eq!(running(RunParams::default()), 2);
    assert_eq!(running(RunParams::default().set("mode", "fine")), 1);
    assert_eq!(r.about(PortType::Alto).title.get("es"), "Page file");
    assert_ne!(r.about(PortType::Image).title.get("es"), "");
    // a run is checked without the steps it leaves out: a service that none of the others calls is no mistake
    let mut without = r.clone();
    without.nodes.iter_mut().for_each(|n| n.uses.clear());
    assert!(check(&without, &cat()).is_ok());
    // no model server is asked for
    assert!(r.models.is_empty());

    for (from, to, wrong) in [
        (
            "{model: finder, licence",
            "{licence",
            "`model` or a `title`",
        ),
        ("model: finder", "model: \" \"", "empty"),
        ("licence: Apache-2.0", "licence: \"\"", "empty"),
        (
            "${params.mode}\", plain]}}",
            "${params.mood}\", plain]}}",
            "`mood`",
        ),
        (
            "  alto: {title: Page",
            "  alt: {title: Page",
            "UnknownType(\"alt\")",
        ),
        ("title: Page file", "title: \"\"", "type `alto`, title"),
        (
            "doc: One line",
            "doc: {e: One line}",
            "field `TextLine`, doc",
        ),
        (
            "title: Standard reader",
            "title: \"\"",
            "model of `layout`, title",
        ),
        (
            "{name: alto, type: alto, wire",
            "{name: alto, type: alto, title: \"\", wire",
            "port `alto`, title",
        ),
    ] {
        assert!(y.contains(from), "{from}");
        let errs = check(&recipe(&y.replacen(from, to, 1)), &cat()).unwrap_err();
        let said = format!("{errs:?}");
        assert!(errs.len() == 1 && said.contains(wrong), "{to}: {said}");
    }
}
