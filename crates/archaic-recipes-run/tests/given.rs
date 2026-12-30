//! A given output in a run: the step is never called, what only fed it is not called either, and the page goes on from the value the host put in.
use archaic_recipes_core::{PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::transform::{Applied, Deps, Ports};
use archaic_recipes_run::{
    OutputWriter, PageInput, ServiceMap, TransformSet, UsageEvent, UsageSink, Value, catalogue,
    run_with_timeout,
};
use futures::future::BoxFuture;
use futures::stream;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Three steps that add a word to a text, and count their calls: `demo.first`, `demo.second` and `demo.third`.
#[derive(Default)]
struct Counting(Mutex<Vec<String>>);
impl TransformSet for Counting {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        let sig = ServiceSig {
            inputs: [("text".to_string(), PortType::Text)].into(),
            outputs: [("text".to_string(), PortType::Text)].into(),
        };
        ["demo.first", "demo.second", "demo.third"]
            .map(|n| (n.to_string(), sig.clone()))
            .into()
    }
    fn apply(
        &self,
        name: &str,
        ins: &Ports,
        _: &serde_json::Value,
        _: &Deps,
        _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
        self.0.lock().unwrap().push(name.to_owned());
        let Some(Value::Text(t)) = ins.get("text") else {
            return Err("no text".into());
        };
        let word = name.strip_prefix("demo.").unwrap();
        Ok((
            [(
                "text".to_string(),
                Value::Text(Arc::new(format!("{t}+{word}"))),
            )]
            .into(),
            None,
            None,
        ))
    }
}

struct Quiet;
impl UsageSink for Quiet {
    fn record(&self, _: UsageEvent) {}
}

#[derive(Default)]
struct Capture(Mutex<Vec<(String, BTreeMap<String, Value>)>>);
impl OutputWriter for Capture {
    fn write<'a>(
        &'a self,
        page_id: &'a str,
        outputs: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        self.0
            .lock()
            .unwrap()
            .push((page_id.to_owned(), outputs.clone()));
        Box::pin(async { Ok(()) })
    }
}

const DRAWING: &str = "name: demo\nversion: 1\nmeter: page\ninputs: [{name: text, type: text}]\noutputs: [{name: result, type: text, wire: third.text}]\nnodes:\n\
- {id: first, name: demo.first, inputs: {text: input.text}, outputs: {text: text}, gives: [one]}\n\
- {id: second, name: demo.second, inputs: {text: first.text}, outputs: {text: text}, gives: [two], needs: [one]}\n\
- {id: third, name: demo.third, inputs: {text: second.text}, outputs: {text: text}}\n";

async fn run(
    recipe: &Recipe,
    inputs: Vec<(&str, &str)>,
) -> (Vec<String>, String, usize, Vec<String>) {
    let set = Arc::new(Counting::default());
    let plan = check(recipe, &catalogue(&*set)).unwrap();
    let out = Arc::new(Capture::default());
    struct Shared(Arc<Capture>);
    impl OutputWriter for Shared {
        fn write<'a>(
            &'a self,
            p: &'a str,
            o: &'a BTreeMap<String, Value>,
        ) -> BoxFuture<'a, std::io::Result<()>> {
            self.0.write(p, o)
        }
    }
    let page = PageInput {
        id: "p1".into(),
        inputs: inputs
            .into_iter()
            .map(|(k, v)| (k.to_string(), Value::Text(Arc::new(v.to_string()))))
            .collect(),
    };
    let s = run_with_timeout(
        set.clone(),
        &plan,
        stream::iter(vec![page]),
        &ServiceMap::default(),
        Arc::new(Quiet),
        &Shared(out.clone()),
        Duration::from_secs(30),
    )
    .await;
    let calls = set.0.lock().unwrap().clone();
    let got = out.0.lock().unwrap();
    let text = got
        .first()
        .and_then(|(_, o)| {
            o.values().find_map(|v| {
                if let Value::Text(t) = v {
                    Some((**t).clone())
                } else {
                    None
                }
            })
        })
        .unwrap_or_default();
    (
        calls,
        text,
        s.pages_ok,
        s.pages_failed.iter().map(|f| f.1.clone()).collect(),
    )
}

#[tokio::test]
async fn a_run_without_anything_given_is_what_it_was() {
    let r = Recipe::from_yaml(DRAWING).unwrap();
    assert_eq!(
        run(&r, vec![("text", "x")]).await,
        (
            vec![
                "demo.first".into(),
                "demo.second".into(),
                "demo.third".into()
            ],
            "x+first+second+third".into(),
            1,
            vec![]
        )
    );
    assert_eq!(
        run(&r.given(&[]).unwrap(), vec![("text", "x")]).await,
        run(&r, vec![("text", "x")]).await
    );
}

#[tokio::test]
async fn a_given_step_is_never_called_and_the_page_goes_on_from_the_value_put_in() {
    let r = Recipe::from_yaml(DRAWING)
        .unwrap()
        .given(&[("second", "text")])
        .unwrap();
    let (calls, text, ok, failed) = run(&r, vec![("text", "x"), ("given.second.text", "G")]).await;
    assert_eq!((ok, failed), (1, vec![]));
    assert_eq!(
        calls,
        ["demo.third"],
        "neither `second` nor `first`, which only fed it, was called"
    );
    assert_eq!(text, "G+third");
}

#[tokio::test]
async fn the_step_before_a_given_one_is_called_when_something_else_reads_it() {
    let r = Recipe::from_yaml(DRAWING)
        .unwrap()
        .given(&[("first", "text")])
        .unwrap();
    let (calls, text, ..) = run(&r, vec![("text", "x"), ("given.first.text", "G")]).await;
    assert_eq!(calls, ["demo.second", "demo.third"]);
    assert_eq!(text, "G+second+third");
}

#[tokio::test]
async fn a_page_that_comes_without_the_given_input_fails_by_itself_and_names_it() {
    let r = Recipe::from_yaml(DRAWING)
        .unwrap()
        .given(&[("second", "text")])
        .unwrap();
    let (calls, _, ok, failed) = run(&r, vec![("text", "x")]).await;
    assert_eq!((calls.len(), ok), (0, 0));
    assert!(
        failed.iter().any(|f| f.contains("given.second.text")),
        "{failed:?}"
    );
}
