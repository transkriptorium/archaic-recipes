//! A contract service: declared by a transform set, called by the engine's generic client, its JSON reply read by a transform.
use archaic_recipes_core::{CheckError, Contract, PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::transform::{Applied, Deps, Ports};
use archaic_recipes_run::{
    DirWriter, NoTransforms, PageInput, ServiceMap, TransformSet, UsageEvent, UsageSink, Value,
    catalogue, run_with_timeout,
};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use futures::stream;
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use std::time::Duration;

const SET_YAML: &str = "\
segmenter: {path: /page, request: image, inputs: {image: image}, outputs: {lines: json}, headers: {X-Mode: fast}, timeout_secs: 30}
scorer: {path: /score, request: json, inputs: {lines: json}, outputs: {score: json}}
reader: {path: /page, request: multipart, inputs: {image: image, hint: json}, outputs: {lines: json}}
looker: {path: /page, request: multipart, inputs: {image: image}, outputs: {lines: json}}
";

/// A set that declares a line segmenter at /page and a scorer at /score, and one transform counting the lines it gets.
struct Set;
impl TransformSet for Set {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        let json = |p: &str| BTreeMap::from([(p.to_string(), PortType::Json)]);
        BTreeMap::from([(
            "lines.count".to_string(),
            ServiceSig {
                inputs: json("lines"),
                outputs: BTreeMap::from([("n".to_string(), PortType::Text)]),
            },
        )])
    }
    fn services(&self) -> BTreeMap<String, Contract> {
        serde_yaml::from_str(SET_YAML).unwrap()
    }
    fn apply(
        &self,
        _: &str,
        ins: &Ports,
        _: &serde_json::Value,
        _: &Deps,
        _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
        let Some(Value::Json(j)) = ins.get("lines") else {
            return Err("no lines".into());
        };
        let n = j.as_array().ok_or("lines is not a list")?.len();
        Ok((
            [("n".to_string(), Value::Text(Arc::new(n.to_string())))].into(),
            None,
            None,
        ))
    }
}

const RECIPE: &str = "name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\n\
outputs: [{name: n, type: text, wire: count.n}, {name: score, type: json, wire: score.score}]\n\
nodes:\n\
- {id: seg, service: segmenter, retries: 1, inputs: {image: input.image}, outputs: {lines: json}}\n\
- {id: count, name: lines.count, inputs: {lines: seg.lines}, outputs: {n: text}}\n\
- {id: score, service: scorer, inputs: {lines: seg.lines}, outputs: {score: json}}\n";

#[derive(Default)]
struct Mock {
    calls: AtomicUsize,
    fail_first: AtomicUsize,
    seen: Mutex<Vec<(String, String, Vec<u8>)>>, // (page id, X-Mode, body) of each /page call
    scored: Mutex<Vec<serde_json::Value>>,
}

/// Refuses what it gets, as a service that checks its params does.
async fn refuse(State(m): State<Arc<Mock>>) -> (StatusCode, Vec<u8>) {
    m.calls.fetch_add(1, SeqCst);
    let mut body = br#"{"error": "params", "field": "/factor", "message": ""#.to_vec();
    body.extend([b'x'; 5000]);
    body.push(0xff);
    (StatusCode::UNPROCESSABLE_ENTITY, body)
}

async fn page(State(m): State<Arc<Mock>>, h: HeaderMap, body: Bytes) -> (StatusCode, String) {
    if m.calls.fetch_add(1, SeqCst) < m.fail_first.load(SeqCst) {
        return (StatusCode::BAD_GATEWAY, String::new());
    }
    let hv = |k: &str| h.get(k).map_or("", |v| v.to_str().unwrap()).to_string();
    m.seen
        .lock()
        .unwrap()
        .push((hv("x-page-id"), hv("x-mode"), body.to_vec()));
    (
        StatusCode::OK,
        r#"{"lines": [{"id": 1}, {"id": 2}, {"id": 3}], "extra": 0}"#.into(),
    )
}

async fn score(State(m): State<Arc<Mock>>, body: Bytes) -> (StatusCode, String) {
    m.scored
        .lock()
        .unwrap()
        .push(serde_json::from_slice(&body).unwrap());
    (StatusCode::OK, r#"{"score": 0.5}"#.into())
}

async fn serve(m: Arc<Mock>) -> ServiceMap {
    let app = Router::new()
        .route("/page", post(page))
        .route("/score", post(score))
        .route("/refuse", post(refuse))
        .with_state(m);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    ServiceMap::from_yaml(&format!(
        "segmenter: {url}\nscorer: {url}\nreader: {url}\nlooker: {url}\n"
    ))
    .unwrap()
}

struct Quiet;
impl UsageSink for Quiet {
    fn record(&self, _: UsageEvent) {}
}

async fn run_one(
    m: Arc<Mock>,
    name: &str,
    recipe: &str,
) -> (archaic_recipes_run::RunSummary, std::path::PathBuf) {
    let svc = serve(m).await;
    let plan = check(&Recipe::from_yaml(recipe).unwrap(), &catalogue(&Set)).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "archaic-recipes-contract-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let page = PageInput {
        id: "p1".into(),
        inputs: [(
            "image".to_string(),
            Value::Image(Arc::new(Bytes::from_static(b"img"))),
        )]
        .into(),
    };
    let s = run_with_timeout(
        Arc::new(Set),
        &plan,
        stream::iter(vec![page]),
        &svc,
        Arc::new(Quiet),
        &DirWriter(dir.clone()),
        Duration::from_secs(60),
    )
    .await;
    (s, dir)
}

#[test]
fn check_accepts_a_declared_service_without_a_path() {
    assert!(check(&Recipe::from_yaml(RECIPE).unwrap(), &catalogue(&Set)).is_ok());
}

#[test]
fn check_refuses_a_wrong_input_type_and_an_unknown_service() {
    let wrong = RECIPE.replace(
        "inputs: {lines: seg.lines}, outputs: {score",
        "inputs: {lines: count.n}, outputs: {score",
    );
    let errs = check(&Recipe::from_yaml(&wrong).unwrap(), &catalogue(&Set)).unwrap_err();
    assert_eq!(
        errs,
        [CheckError::TypeMismatch {
            node: "score".into(),
            port: "lines".into(),
            expected: PortType::Json,
            found: PortType::Text,
        }]
    );
    // without the set, `segmenter` is unknown again (and a node with no path is refused)
    let errs = check(
        &Recipe::from_yaml(RECIPE).unwrap(),
        &catalogue(&NoTransforms),
    )
    .unwrap_err();
    assert!(
        errs.contains(&CheckError::UnknownService("segmenter".into())),
        "{errs:?}"
    );
    let pero = RECIPE.replace("service: segmenter,", "service: pero,");
    let errs = check(&Recipe::from_yaml(&pero).unwrap(), &catalogue(&Set)).unwrap_err();
    assert!(errs.contains(&CheckError::NoPath("seg".into())), "{errs:?}");
}

#[tokio::test]
async fn a_run_calls_the_service_and_feeds_its_json_to_the_transform() {
    let m = Arc::new(Mock::default());
    let (s, dir) = run_one(m.clone(), "run", RECIPE).await;
    assert_eq!(
        (s.pages_ok, s.pages_failed.len()),
        (1, 0),
        "{:?}",
        s.pages_failed
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("p1.count.n.txt")).unwrap(),
        "3"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("p1.score.score.json")).unwrap(),
        "0.5"
    );
    // the image went as the raw body, with the page id and the declared header
    assert_eq!(
        *m.seen.lock().unwrap(),
        [("p1".into(), "fast".into(), b"img".to_vec())]
    );
    // a JSON request posts its inputs as one object keyed by port
    assert_eq!(
        *m.scored.lock().unwrap(),
        [serde_json::json!({"lines": [{"id": 1}, {"id": 2}, {"id": 3}]})]
    );
}

/// Two models of one service are two servers: each step goes to the services entry its model is named by.
#[tokio::test]
async fn a_step_calls_the_server_of_its_model() {
    let (old, new, other) = (
        Arc::new(Mock::default()),
        Arc::new(Mock::default()),
        Arc::new(Mock::default()),
    );
    let url = |m: &ServiceMap| m.0["segmenter"].first().to_string();
    let (o, n, x) = (
        serve(old.clone()).await,
        serve(new.clone()).await,
        serve(other.clone()).await,
    );
    let svc = ServiceMap::from_yaml(&format!(
        "segmenter: {}\nold: {}\nnew: {}\nscorer: {}\n",
        url(&x),
        url(&o),
        url(&n),
        url(&x)
    ))
    .unwrap();
    let step = |m: &str| {
        format!(
            "- {{id: {m}, service: segmenter, model: {m}, inputs: {{image: input.image}}, outputs: {{lines: json}}}}\n"
        )
    };
    let y = format!(
        "name: t\nversion: 1\nmeter: page\ninputs: [{{name: image, type: image}}]\n\
         models:\n  old: {{service: segmenter, model: a, version: 1}}\n  new: {{service: segmenter, model: a, version: 2}}\n\
         nodes:\n{}{}",
        step("old"),
        step("new")
    );
    let plan = check(&Recipe::from_yaml(&y).unwrap(), &catalogue(&Set)).unwrap();
    let plan = &plan;
    let run = |svc: ServiceMap| async move {
        let page = PageInput {
            id: "p1".into(),
            inputs: [(
                "image".to_string(),
                Value::Image(Arc::new(Bytes::from_static(b"img"))),
            )]
            .into(),
        };
        let dir = std::env::temp_dir().join(format!(
            "archaic-recipes-contract-{}-models",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        run_with_timeout(
            Arc::new(Set),
            plan,
            stream::iter(vec![page]),
            &svc,
            Arc::new(Quiet),
            &DirWriter(dir),
            Duration::from_secs(60),
        )
        .await
    };
    let s = run(svc.clone()).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let calls = |m: &Mock| m.calls.load(SeqCst);
    assert_eq!((calls(&old), calls(&new), calls(&other)), (1, 1, 0));
    // never another model's server in its place
    let mut less = svc;
    less.0.remove("new");
    let s = run(less).await;
    assert_eq!(s.pages_ok, 0);
    let why = format!("{:?}", s.pages_failed);
    assert!(why.contains("`new` is not in services.yaml"), "{why}");
    assert_eq!(calls(&other), 0);
}

#[tokio::test]
async fn a_5xx_is_retried() {
    let m = Arc::new(Mock::default());
    m.fail_first.store(1, SeqCst);
    let (s, dir) = run_one(m.clone(), "retry", RECIPE).await;
    assert_eq!(
        (s.pages_ok, s.pages_failed.len()),
        (1, 0),
        "{:?}",
        s.pages_failed
    );
    assert_eq!(m.calls.load(SeqCst), 2);
    assert_eq!(
        std::fs::read_to_string(dir.join("p1.count.n.txt")).unwrap(),
        "3"
    );
}

/// What the service says is the only thing that tells whoever runs the recipe what is wrong.
#[tokio::test]
async fn a_4xx_is_not_retried_and_its_error_quotes_the_start_of_the_answer() {
    let m = Arc::new(Mock::default());
    let recipe = RECIPE.replace("service: segmenter,", "service: segmenter, path: /refuse,");
    let (s, _) = run_one(m.clone(), "refused", &recipe).await;
    assert_eq!((s.pages_ok, m.calls.load(SeqCst)), (0, 1));
    let e = &s.pages_failed[0].1;
    assert!(
        e.contains("service returned 422 Unprocessable Entity: {\"error\": \"params\", \"field\": \"/factor\""),
        "{e}"
    );
    assert!(e.len() < 700, "{}", e.len());
}

/// An image and JSON in one request; and one image alone comes the same way, so that the service reads one form only.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_that_takes_a_form_gets_a_part_for_each_input() {
    let m = Arc::new(Mock::default());
    let recipe = "name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\n\
         outputs: [{name: lines, type: json, wire: read.lines}]\nnodes:\n\
         - {id: look, service: looker, params: {a: 1}, inputs: {image: input.image}, outputs: {lines: json}}\n\
         - {id: read, service: reader, params: {a: 2}, inputs: {image: input.image, hint: look.lines}, outputs: {lines: json}}\n";
    let (s, _) = run_one(m.clone(), "form", recipe).await;
    assert_eq!(s.pages_ok, 1, "{:?}", s.pages_failed);
    let seen = m.seen.lock().unwrap();
    let bodies: Vec<String> = seen
        .iter()
        .map(|(_, _, b)| String::from_utf8(b.clone()).unwrap())
        .collect();
    let part = |name: &str, data: &str| format!("form-data; name=\"{name}\"\r\n\r\n{data}\r\n--");
    let has = |n: usize, all: &[String]| all.iter().all(|p| bodies[n].contains(p));
    assert!(
        has(0, &[part("params", r#"{"a":1}"#), part("image", "img")]),
        "{}",
        bodies[0]
    );
    let hint = r#"[{"id":1},{"id":2},{"id":3}]"#;
    assert!(
        has(
            1,
            &[
                part("params", r#"{"a":2}"#),
                part("image", "img"),
                part("hint", hint)
            ]
        ),
        "{}",
        bodies[1]
    );
}
