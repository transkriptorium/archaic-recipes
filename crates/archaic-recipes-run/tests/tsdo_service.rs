//! A service that takes and gives a page document is a block like any other: the engine carries the document as JSON, the host's reader looks at it when it
//! arrives, and what the host does not read stays as the service left it.
use archaic_recipes_core::{CheckError, Contract, PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::transform::{Applied, Deps, Ports};
use archaic_recipes_run::{
    AnyTsdo, DirWriter, PageInput, ServiceMap, TransformSet, TsdoDoc, UsageEvent, UsageSink, Value,
    catalogue, run_with_timeout,
};
use axum::{Router, body::Bytes, extract::State, http::HeaderMap, routing::post};
use futures::stream;
use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The host's page: any JSON with a list of `regions`.
struct Page(serde_json::Value);
impl AnyTsdo for Page {
    fn to_json(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(&self.0).map_err(|e| e.to_string())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn read(doc: &TsdoDoc) -> Result<Arc<dyn AnyTsdo>, String> {
    doc.page(|_, bytes| {
        let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        match v.get("regions").is_some_and(|r| r.is_array()) {
            true => Ok(Arc::new(Page(v)) as Arc<dyn AnyTsdo>),
            false => Err("no `regions` list".into()),
        }
    })
}

const CONTRACTS: &str = "\
echo_json: {path: /echo, request: json, inputs: {page: tsdo}, outputs: {page: tsdo}}
upper: {path: /upper, request: multipart, inputs: {page: tsdo}, outputs: {page: tsdo}}
echo_form: {path: /echo, request: multipart, inputs: {page: tsdo, extra: json}, outputs: {page: tsdo}}
";

struct Set;
impl TransformSet for Set {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        let sig = ServiceSig {
            inputs: BTreeMap::from([("page".to_string(), PortType::Tsdo)]),
            outputs: BTreeMap::from([("n".to_string(), PortType::Text)]),
        };
        BTreeMap::from([
            ("regions.count".to_string(), sig.clone()),
            ("lines.text".to_string(), sig),
        ])
    }
    fn services(&self) -> BTreeMap<String, Contract> {
        serde_yaml::from_str(CONTRACTS).unwrap()
    }
    fn read_tsdo(&self, doc: &TsdoDoc) -> Result<(), String> {
        read(doc).map(|_| ())
    }
    fn apply(
        &self,
        name: &str,
        ins: &Ports,
        _: &serde_json::Value,
        _: &Deps,
        _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
        let Some(Value::Tsdo(d)) = ins.get("page") else {
            return Err("no page".into());
        };
        let page = read(d)?;
        let page = page.as_any().downcast_ref::<Page>().ok_or("not a page")?;
        if name == "lines.text" {
            // the text of every line of every region, in the order of the ids: what a later step of a recipe can read
            let mut texts = vec![];
            for r in page.0["text_regions"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
            {
                for l in r["text_lines"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values())
                {
                    texts.push(l["text"].as_str().unwrap_or_default().to_owned());
                }
            }
            texts.sort();
            return Ok((
                [("n".to_string(), Value::Text(Arc::new(texts.join("|"))))].into(),
                None,
                None,
            ));
        }
        let n = page.0["regions"].as_array().map_or(0, Vec::len);
        let seen = page.0.get("seen").map_or("-".into(), |s| s.to_string());
        Ok((
            [(
                "n".to_string(),
                Value::Text(Arc::new(format!("{n} {seen}"))),
            )]
            .into(),
            None,
            None,
        ))
    }
}

#[derive(Default)]
struct Mock {
    /// What the service answers: the page with a field added, or something else.
    answer: Mutex<String>,
    seen: Mutex<Vec<(String, Vec<u8>)>>,
}

async fn echo(State(m): State<Arc<Mock>>, h: HeaderMap, body: Bytes) -> String {
    let ct = h
        .get("content-type")
        .map_or(String::new(), |v| v.to_str().unwrap().to_owned());
    m.seen.lock().unwrap().push((ct, body.to_vec()));
    let a = m.answer.lock().unwrap().clone();
    if !a.is_empty() {
        return a;
    }
    // the page as it came, in a part or in the body, with one field added: the answer is {"page": ...}
    let text = String::from_utf8_lossy(&body).to_string();
    let json = text
        .split_once("\r\n\r\n")
        .and_then(|(_, rest)| rest.split_once("\r\n--"))
        .map(|(j, _)| j.to_owned());
    let mut doc: serde_json::Value = match json {
        Some(_) => {
            // multipart: `params` is the first part, the page the second
            let part = text.split("name=\"page\"\r\n\r\n").nth(1).unwrap();
            serde_json::from_str(part.split("\r\n--").next().unwrap()).unwrap()
        }
        None => serde_json::from_slice::<serde_json::Value>(&body).unwrap()["page"].clone(),
    };
    doc["seen"] = serde_json::json!(true);
    serde_json::json!({ "page": doc }).to_string()
}

/// The service of `docs/service-block.md`, in Rust: the text of every line in capitals, the rest of the document as it came.
async fn upper(body: Bytes) -> String {
    let text = String::from_utf8_lossy(&body).to_string();
    let part = text.split("name=\"page\"\r\n\r\n").nth(1).unwrap();
    let mut doc: serde_json::Value =
        serde_json::from_str(part.split("\r\n--").next().unwrap()).unwrap();
    for region in doc["text_regions"]
        .as_object_mut()
        .into_iter()
        .flat_map(|m| m.values_mut())
    {
        for line in region["text_lines"]
            .as_object_mut()
            .into_iter()
            .flat_map(|m| m.values_mut())
        {
            let t = line["text"].as_str().unwrap_or_default().to_uppercase();
            line["text"] = serde_json::json!(t);
        }
    }
    serde_json::json!({ "page": doc }).to_string()
}

async fn serve(m: Arc<Mock>, most_mib: Option<u16>) -> ServiceMap {
    let app = Router::new()
        .route("/echo", post(echo))
        .route("/upper", post(upper))
        .with_state(m);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let cap = most_mib.map_or(String::new(), |n| format!(", max_answer_mib: {n}"));
    ServiceMap::from_yaml(&format!(
        "echo_json: {{url: '{url}'{cap}}}\necho_form: {{url: '{url}'{cap}}}\nupper: {{url: '{url}'{cap}}}\n"
    ))
    .unwrap()
}

struct Quiet;
impl UsageSink for Quiet {
    fn record(&self, _: UsageEvent) {}
}

fn recipe(service: &str) -> String {
    let extra = match service {
        "echo_form" => ", extra: input.extra",
        _ => "",
    };
    let inputs = match service {
        "echo_form" => "[{name: page, type: tsdo}, {name: extra, type: json}]",
        _ => "[{name: page, type: tsdo}]",
    };
    let transform = if service == "upper" {
        "lines.text"
    } else {
        "regions.count"
    };
    format!(
        "name: t\nversion: 1\nmeter: page\ninputs: {inputs}\n\
outputs: [{{name: n, type: text, wire: count.n}}]\n\
nodes:\n\
- {{id: svc, service: {service}, inputs: {{page: input.page{extra}}}, outputs: {{page: tsdo}}}}\n\
- {{id: count, name: {transform}, inputs: {{page: svc.page}}, outputs: {{n: text}}}}\n"
    )
}

const PAGE: &str = r#"{"regions": [{"id": "a"}, {"id": "b"}], "tags": {"keep": ["me", {"nested": 1}]}, "unknown_to_the_host": 7}"#;

async fn run_one(
    m: Arc<Mock>,
    service: &str,
    most_mib: Option<u16>,
    page: &str,
) -> (archaic_recipes_run::RunSummary, std::path::PathBuf) {
    let svc = serve(m, most_mib).await;
    let plan = check(
        &Recipe::from_yaml(&recipe(service)).unwrap(),
        &catalogue(&Set),
    )
    .unwrap();
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "archaic-recipes-tsdo-service-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut inputs: BTreeMap<String, Value> = [(
        "page".to_string(),
        Value::Tsdo(Arc::new(TsdoDoc::from_file(
            "p1.json".into(),
            Bytes::from(page.to_owned()),
        ))),
    )]
    .into();
    inputs.insert(
        "extra".into(),
        Value::Json(Arc::new(serde_json::json!({"k": 1}))),
    );
    let s = run_with_timeout(
        Arc::new(Set),
        &plan,
        stream::iter(vec![PageInput {
            id: "p1".into(),
            inputs,
        }]),
        &svc,
        Arc::new(Quiet),
        &DirWriter(dir.clone()),
        Duration::from_secs(60),
    )
    .await;
    (s, dir)
}

#[tokio::test]
async fn a_page_document_goes_to_a_service_and_comes_back_with_what_it_added() {
    for service in ["echo_json", "echo_form"] {
        let m = Arc::new(Mock::default());
        let (s, dir) = run_one(m.clone(), service, None, PAGE).await;
        assert_eq!(
            (s.pages_ok, s.pages_failed.len()),
            (1, 0),
            "{service} {:?}",
            s.pages_failed
        );
        // two regions, and the field the service added
        assert_eq!(
            std::fs::read_to_string(dir.join("p1.count.n.txt")).unwrap(),
            "2 true",
            "{service}"
        );
        let (ct, body) = m.seen.lock().unwrap()[0].clone();
        let body = String::from_utf8_lossy(&body).to_string();
        assert!(body.contains("unknown_to_the_host"), "{service}: {body}");
        assert!(
            ct.starts_with(if service == "echo_json" {
                "application/json"
            } else {
                "multipart/form-data"
            }),
            "{ct}"
        );
    }
}

/// A recipe that goes on from the service's page keeps every field of it, also those the host's reader has no name for.
#[tokio::test]
async fn what_the_host_does_not_read_is_what_the_service_gave() {
    let m = Arc::new(Mock::default());
    *m.answer.lock().unwrap() =
        r#"{"page": {"regions": [], "tags": {"keep": ["me", {"nested": 1}]}, "unknown_to_the_host": 7}}"#.into();
    let (s, dir) = run_one(m, "echo_json", None, PAGE).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    assert_eq!(
        std::fs::read_to_string(dir.join("p1.count.n.txt")).unwrap(),
        "0 -"
    );
}

#[tokio::test]
async fn an_answer_that_is_no_page_document_fails_the_step_of_the_service() {
    for (answer, why) in [
        (r#"{"page": "text"}"#, "expected a page document"),
        (
            r#"{"page": {"lines": []}}"#,
            "gave no page document in `page`",
        ),
        (r#"{"other": {}}"#, "no `page` field"),
    ] {
        let m = Arc::new(Mock::default());
        *m.answer.lock().unwrap() = answer.into();
        let (s, _) = run_one(m, "echo_json", None, PAGE).await;
        assert_eq!(s.pages_ok, 0, "{answer}");
        let said = format!("{:?}", s.pages_failed);
        // the step that failed is the service's own, not the one that opens the page
        assert!(
            said.contains("svc") && !said.contains("count"),
            "{answer}: {said}"
        );
        assert!(said.contains(why), "{answer}: {said}");
        if why.starts_with("gave") {
            assert!(said.contains("service `echo_json`"), "{said}");
        }
    }
}

#[tokio::test]
async fn the_limit_on_the_size_of_an_answer_applies_to_a_page_document() {
    let m = Arc::new(Mock::default());
    let big = format!(
        r#"{{"page": {{"regions": [], "pad": "{}"}}}}"#,
        "x".repeat(2 << 20)
    );
    *m.answer.lock().unwrap() = big;
    let (s, _) = run_one(m, "echo_json", Some(1), PAGE).await;
    assert_eq!(s.pages_ok, 0);
    let said = format!("{:?}", s.pages_failed);
    assert!(
        said.contains("is larger than") && said.contains("echo_json"),
        "{said}"
    );
}

#[test]
fn the_check_refuses_what_a_service_cannot_carry_and_a_name_that_clashes() {
    let bad = |yaml: &str| -> Vec<CheckError> {
        struct S(String);
        impl TransformSet for S {
            fn signatures(&self) -> BTreeMap<String, ServiceSig> {
                BTreeMap::new()
            }
            fn services(&self) -> BTreeMap<String, Contract> {
                serde_yaml::from_str(&self.0).unwrap()
            }
            fn apply(
                &self,
                _: &str,
                _: &Ports,
                _: &serde_json::Value,
                _: &Deps,
                _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
            ) -> Result<Applied, String> {
                Err(String::new())
            }
        }
        let recipe = "name: t\nversion: 1\nmeter: page\ninputs: [{name: page, type: tsdo}]\noutputs: [{name: page, type: tsdo, wire: s.page}]\nnodes:\n- {id: s, service: x, inputs: {page: input.page}, outputs: {page: tsdo}}\n";
        check(
            &Recipe::from_yaml(recipe).unwrap(),
            &catalogue(&S(yaml.into())),
        )
        .unwrap_err()
    };
    let e = format!(
        "{:?}",
        bad("x: {path: /p, request: json, inputs: {page: tsdo}, outputs: {page: file}}")
    );
    assert!(e.contains("no file and no files"), "{e}");
    let e = format!(
        "{:?}",
        bad("x: {path: /p, request: json, inputs: {params: tsdo}, outputs: {page: tsdo}}")
    );
    assert!(e.contains("`params` clashes"), "{e}");
    let e = format!(
        "{:?}",
        bad("x: {path: /p, request: json, inputs: {page: pool}, outputs: {page: tsdo}}")
    );
    assert!(e.contains("no image or pool"), "{e}");
    // a node that wires an input called `params`
    let recipe = "name: t\nversion: 1\nmeter: page\ninputs: [{name: page, type: tsdo}]\noutputs: [{name: page, type: tsdo, wire: s.page}]\nnodes:\n- {id: s, service: echo_json, inputs: {params: input.page}, outputs: {page: tsdo}}\n";
    let e = check(&Recipe::from_yaml(recipe).unwrap(), &catalogue(&Set)).unwrap_err();
    assert!(format!("{e:?}").contains("`params` clashes"), "{e:?}");
}

/// The example of `docs/service-block.md`: a service that puts the text of every line in capitals, and a page that carries more than the host's reader knows.
#[tokio::test]
async fn the_example_of_the_docs_makes_the_text_of_every_line_capitals() {
    let page = r#"{"regions": [], "text_regions": {"r1": {"text_lines": {"l1": {"text": "hello world"}, "l2": {"text": "second line"}}}}}"#;
    let (s, dir) = run_one(Arc::new(Mock::default()), "upper", None, page).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    assert_eq!(
        std::fs::read_to_string(dir.join("p1.count.n.txt")).unwrap(),
        "HELLO WORLD|SECOND LINE"
    );
}
