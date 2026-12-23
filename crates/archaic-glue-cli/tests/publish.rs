//! The publisher, against a registry that is a map in memory.
#[path = "common/elf.rs"]
mod elf;

use archaic_glue_cli::compile::hex;
use archaic_glue_cli::image::{LABEL, Registry};
use archaic_glue_cli::program::Signature;
use archaic_glue_cli::publisher::{Publisher, within};
use archaic_glue_cli::receipt::{Facts, Key, Receipt, encode, now};
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::{Arc, Mutex};

const ACCOUNT: &str = "Basic cHVzaDpzZWNyZXQ="; // push:secret

/// By path; and where an upload is sent.
#[derive(Clone, Default)]
struct Store(Arc<Mutex<BTreeMap<String, Vec<u8>>>>, Option<String>);

fn digest(b: &[u8]) -> String {
    format!("sha256:{}", hex(Sha256::digest(b)))
}

async fn answer(State(s): State<Store>, m: Method, u: Uri, h: HeaderMap, body: Bytes) -> Response {
    if h.get("authorization").is_none_or(|a| a != ACCOUNT) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut all = s.0.lock().unwrap();
    let path = u.path().to_string();
    let repo = path.split("/blobs/").next().unwrap();
    match m {
        Method::GET | Method::HEAD => match all.get(&path) {
            Some(b) => b.clone().into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        Method::POST => {
            let to = format!("{}{repo}/blobs/up?state=a", s.1.clone().unwrap_or_default());
            (StatusCode::ACCEPTED, [("location", to)]).into_response()
        }
        _ if path.ends_with("/blobs/up") => {
            let d = u
                .query()
                .unwrap()
                .split("digest=")
                .nth(1)
                .unwrap()
                .replace("%3A", ":");
            assert_eq!(d, digest(&body));
            all.insert(format!("{repo}/blobs/{d}"), body.to_vec());
            StatusCode::CREATED.into_response()
        }
        _ => {
            let repo = path.split("/manifests/").next().unwrap();
            all.insert(format!("{repo}/manifests/{}", digest(&body)), body.to_vec());
            all.insert(path, body.to_vec());
            StatusCode::CREATED.into_response()
        }
    }
}

async fn serve(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    at
}

/// A base of one layer, as an index of two machines' images. Gives its digest.
fn base(s: &Store) -> String {
    let mut all = s.0.lock().unwrap();
    let mut put = |kind: &str, v: Vec<u8>| {
        let d = digest(&v);
        all.insert(format!("/v2/base/{kind}/{d}"), v);
        d
    };
    let layer = put("blobs", b"a layer".into());
    let config = json!({"architecture": "amd64", "os": "linux", "config": {"Env": ["PATH=/bin"], "Cmd": ["sh"], "User": "0"},
        "rootfs": {"type": "layers", "diff_ids": ["sha256:aa"]}, "history": [{}]});
    let config = config.to_string().into_bytes();
    let size = config.len();
    let config = put("blobs", config);
    let oci = "application/vnd.oci.image";
    let m = json!({"schemaVersion": 2, "mediaType": format!("{oci}.manifest.v1+json"),
        "config": {"mediaType": format!("{oci}.config.v1+json"), "digest": config, "size": size},
        "layers": [{"mediaType": format!("{oci}.layer.v1.tar+gzip"), "digest": layer, "size": 7}]});
    let m = put("manifests", m.to_string().into());
    let of = |arch: &str, d: &str| json!({"digest": d, "platform": {"os": "linux", "architecture": arch}});
    let index = json!({"schemaVersion": 2, "manifests": [of("s390x", "sha256:00"), of("amd64", &m), of("arm64", &m)]});
    put("manifests", index.to_string().into())
}

fn facts(program: &[u8], fingerprint: char) -> Facts {
    let page = || [("page".to_string(), "pool".to_string())].into();
    Facts {
        signature: Signature {
            name: "reading_vote".into(),
            version: "0.1.0".into(),
            inputs: page(),
            optional: Default::default(),
            outputs: page(),
            params_schema: json!({}),
        },
        fingerprint: format!("sha256:{}", fingerprint.to_string().repeat(64)),
        lock: "lock".into(),
        compiler: "rustc 1.0.0".into(),
        sha256: hex(Sha256::digest(program)),
        at: now(),
    }
}

fn key(text: &str) -> Key {
    let f = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(f.path(), text.repeat(32)).unwrap();
    Key::read(f.path()).unwrap()
}

struct Site {
    store: Store,
    registry: String,
    publisher: String,
}

async fn site(uploads_go_to: Option<&str>) -> Site {
    site_within(uploads_go_to, std::time::Duration::from_secs(60)).await
}

async fn site_within(uploads_go_to: Option<&str>, time: std::time::Duration) -> Site {
    let store = Store(Arc::default(), uploads_go_to.map(String::from));
    let pin = base(&store);
    let registry = serve(Router::new().fallback(answer).with_state(store.clone())).await;
    let auth = Some(("push".to_string(), "secret".to_string()));
    let r = Registry::new(
        &format!("{registry}/archaic"),
        &format!("{registry}/base@{pin}"),
        auth,
        true,
        b"glue".to_vec(),
    );
    let p = Publisher {
        registry: r.unwrap(),
        key: key("k"),
    };
    let publisher = serve(within(p, time)).await;
    Site {
        store,
        registry,
        publisher,
    }
}

async fn publish(s: &Site, receipt: Option<Receipt>, program: &[u8]) -> (u16, Value) {
    let c = reqwest::Client::new().post(format!("http://{}/publish", s.publisher));
    let c = match receipt {
        Some(r) => c.header("X-Receipt", encode(&r)),
        None => c,
    };
    let r = c.body(program.to_vec()).send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap())
}

#[tokio::test]
async fn a_program_of_the_builder_becomes_an_image() {
    let s = site(None).await;
    let program = &elf::plain("a program");
    let receipt = || Some(Receipt::write(&key("k"), &facts(program, 'a')));
    let (status, v) = publish(&s, receipt(), program).await;
    assert_eq!(status, 200, "{v}");
    let image = v["image"].as_str().unwrap();
    let start = format!("{}/archaic/glue-reading-vote@", s.registry);
    let d = image.strip_prefix(&start).unwrap();
    assert!(v["catalogue"].as_str().unwrap().contains(image));

    let all = s.store.0.lock().unwrap().clone();
    let repo = "/v2/archaic/glue-reading-vote";
    let m = &all[&format!("{repo}/manifests/0.1.0")];
    assert_eq!(digest(m), d);
    let m: Value = serde_json::from_slice(m).unwrap();
    assert_eq!(m["layers"].as_array().unwrap().len(), 3);
    let blob = |d: &Value| &all[&format!("{repo}/blobs/{}", d["digest"].as_str().unwrap())];
    assert_eq!(blob(&m["layers"][0]), b"a layer");
    let unpacked = |n: usize| {
        let (mut tar, mut text) = (vec![], vec![]);
        flate2::read::GzDecoder::new(&blob(&m["layers"][n])[..])
            .read_to_end(&mut tar)
            .unwrap();
        let mut a = tar::Archive::new(&tar[..]);
        let mut files = a.entries().unwrap();
        let mut one = files.next().unwrap().unwrap();
        assert_eq!(one.header().mode().unwrap(), 0o555);
        let name = one.path().unwrap().display().to_string();
        one.read_to_end(&mut text).unwrap();
        assert!(files.next().is_none());
        (name, text, digest(&tar))
    };
    let (ours, theirs) = (unpacked(1), unpacked(2));
    assert_eq!((ours.0.as_str(), &ours.1[..]), ("glue", &b"glue"[..]));
    assert_eq!((theirs.0.as_str(), &theirs.1[..]), ("svc", &program[..]));
    let c: Value = serde_json::from_slice(blob(&m["config"])).unwrap();
    assert_eq!(
        c["rootfs"]["diff_ids"],
        json!(["sha256:aa", ours.2, theirs.2])
    );
    let c = &c["config"];
    assert_eq!(
        (&c["Entrypoint"], &c["User"], c.get("Cmd")),
        (
            &json!(["/glue", "serve", "--closed", "/svc"]),
            &json!("65532:65532"),
            None
        )
    );
    let print = format!("sha256:{}", "a".repeat(64));
    assert_eq!(
        c["Env"],
        json!(["PATH=/bin", format!("GLUE_FINGERPRINT={print}")])
    );
    let label: Value = serde_json::from_str(c["Labels"][LABEL].as_str().unwrap()).unwrap();
    assert_eq!(
        (&label["schema"], &label["name"], &label["fingerprint"]),
        (&json!(1), &json!("glue-reading-vote"), &json!(print))
    );

    // four calls of 512 MiB and `glue`
    assert_eq!(label["memory"]["cpu"]["ram_mib"], 2304);

    // again it is the same; in another registry too
    assert_eq!(publish(&s, receipt(), program).await.1["image"], image);
    let other = site(None).await;
    let v = publish(&other, receipt(), program).await.1;
    assert!(v["image"].as_str().unwrap().ends_with(d), "{v}");

    // the same version with other code
    let (status, v) = publish(
        &s,
        Some(Receipt::write(&key("k"), &facts(&elf::plain("other"), 'b'))),
        &elf::plain("other"),
    )
    .await;
    assert_eq!(status, 409);
    assert!(v["error"].as_str().unwrap().contains(&print), "{v}");
}

#[tokio::test]
async fn only_what_the_builder_signed_is_pushed() {
    let s = site(None).await;
    let before = s.store.0.lock().unwrap().len();
    let good = facts(b"x", 'a');
    let at = |at: u64| Facts { at, ..good.clone() };
    let cases = [
        (None, &b"x"[..], "no receipt"),
        (
            Some(Receipt::write(&key("z"), &good)),
            b"x",
            "not the builder's",
        ),
        (
            Some(Receipt::write(&key("k"), &good)),
            b"y",
            "not the one of the receipt",
        ),
        (
            Some(Receipt::write(&key("k"), &at(now() - 3700))),
            b"x",
            "older than an hour",
        ),
        (
            Some(Receipt::write(&key("k"), &at(now() + 600))),
            b"x",
            "older than an hour",
        ),
    ];
    for (receipt, program, why) in cases {
        let (status, v) = publish(&s, receipt, program).await;
        assert_eq!(status, 403);
        assert!(v["error"].as_str().unwrap().contains(why), "{v}");
    }
    // what it says changed, its signature kept
    let mut r = serde_json::to_value(Receipt::write(&key("k"), &good)).unwrap();
    r["says"] = json!(
        r["says"]
            .as_str()
            .unwrap()
            .replace("reading_vote", "something")
    );
    let (status, _) = publish(&s, serde_json::from_value(r).ok(), b"x").await;
    assert_eq!(status, 403);
    assert_eq!(s.store.0.lock().unwrap().len(), before);
}

#[tokio::test]
async fn the_account_goes_to_no_other_host() {
    let elsewhere = Store::default();
    let host = serve(Router::new().fallback(answer).with_state(elsewhere.clone())).await;
    let s = site(Some(&format!("http://{host}"))).await;
    let (status, v) = publish(
        &s,
        Some(Receipt::write(&key("k"), &facts(&elf::plain("x"), 'a'))),
        &elf::plain("x"),
    )
    .await;
    assert_eq!(status, 502);
    // nor does the answer say where the registry is
    assert_eq!(v, json!({"error": "the registry did not take it"}));
    assert!(!v.to_string().contains("secret"));
    assert!(elsewhere.0.lock().unwrap().is_empty());
}

#[test]
fn a_base_must_be_pinned() {
    let r = Registry::new(
        "registry.example/archaic",
        "gcr.io/distroless/cc-debian13:latest",
        None,
        false,
        vec![],
    );
    assert!(r.err().unwrap().contains("not pinned"));
}

/// The builder looks at this too, and so does `glue serve`. A receipt is no reason to push what loads other libraries.
#[tokio::test]
async fn a_program_that_loads_more_is_not_pushed() {
    let s = site(None).await;
    let before = s.store.0.lock().unwrap().len();
    let program = elf::elf(elf::LOADER, &[(1, "libc.so.6"), (1, "libz.so.1")], "");
    let (status, v) = publish(
        &s,
        Some(Receipt::write(&key("k"), &facts(&program, 'a'))),
        &program,
    )
    .await;
    assert_eq!(status, 403);
    assert!(v["error"].as_str().unwrap().contains("libz.so.1"), "{v}");
    assert_eq!(s.store.0.lock().unwrap().len(), before);
}

/// Says it has 60 MiB and sends the first few bytes: the status it gets all the same.
async fn begun(s: &Site, receipt: Option<Receipt>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut c = tokio::net::TcpStream::connect(&s.publisher).await.unwrap();
    let receipt = receipt.map_or(String::new(), |r| format!("x-receipt: {}\r\n", encode(&r)));
    let head = format!(
        "POST /publish HTTP/1.1\r\nhost: x\r\n{receipt}content-length: 62914560\r\n\r\nabc"
    );
    c.write_all(head.as_bytes()).await.unwrap();
    let mut b = [0; 12];
    c.read_exact(&mut b).await.unwrap();
    String::from_utf8_lossy(&b).into()
}

#[tokio::test]
async fn nothing_is_read_without_a_receipt_and_one_is_read_at_a_time() {
    let s = Arc::new(site(None).await);
    let good = || Some(Receipt::write(&key("k"), &facts(b"x", 'a')));
    let soon = std::time::Duration::from_secs(5);
    for bad in [None, Some(Receipt::write(&key("z"), &facts(b"x", 'a')))] {
        let r = tokio::time::timeout(soon, begun(&s, bad)).await;
        assert_eq!(r.expect("it waits for the body"), "HTTP/1.1 403");
    }
    let slow = tokio::spawn({
        let (s, r) = (s.clone(), good());
        async move { begun(&s, r).await }
    });
    let busy = async {
        loop {
            let (status, v) = publish(&s, good(), b"y").await;
            if status == 429 {
                return v;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let v = tokio::time::timeout(soon, busy).await;
    assert_eq!(v.expect("two at once"), json!({"error": "busy"}));
    slow.abort();
}

/// The registry takes connections and says nothing: one limit for the whole, and the next one has its turn.
#[tokio::test]
async fn a_registry_that_hangs_ends_a_publication_in_time() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nobody = l.local_addr().unwrap().to_string();
    let pin = format!("sha256:{}", "0".repeat(64));
    let r = Registry::new(
        &format!("{nobody}/archaic"),
        &format!("{nobody}/base@{pin}"),
        None,
        true,
        b"glue".to_vec(),
    );
    let p = Publisher {
        registry: r.unwrap(),
        key: key("k"),
    };
    let s = Site {
        store: Store::default(),
        publisher: serve(within(p, std::time::Duration::from_millis(500))).await,
        registry: nobody,
    };
    for _ in 0..2 {
        let from = std::time::Instant::now();
        let (status, v) = publish(
            &s,
            Some(Receipt::write(&key("k"), &facts(&elf::plain("x"), 'a'))),
            &elf::plain("x"),
        )
        .await;
        assert_eq!((status, v), (504, json!({"error": "it took too long"})));
        assert!(from.elapsed() < std::time::Duration::from_secs(5));
    }
}

/// The registry of the base breaks off the first two times it is asked for each thing.
#[tokio::test]
async fn a_base_that_comes_at_the_third_try_is_enough() {
    let store = Store::default();
    let pin = base(&store);
    let seen: Arc<Mutex<BTreeMap<String, u32>>> = Arc::default();
    let shaky = Router::new().fallback(answer).with_state(store.clone());
    let shaky = shaky.layer(axum::middleware::from_fn(
        move |r: axum::extract::Request, next: axum::middleware::Next| {
            let path = r.uri().path().to_string();
            let n = {
                let mut seen = seen.lock().unwrap();
                let n = seen.entry(path.clone()).or_default();
                *n += 1;
                *n
            };
            async move {
                match path.starts_with("/v2/base/") && n < 3 {
                    true => StatusCode::BAD_GATEWAY.into_response(),
                    false => next.run(r).await,
                }
            }
        },
    ));
    let registry = serve(shaky).await;
    let auth = Some(("push".to_string(), "secret".to_string()));
    let r = Registry::new(
        &format!("{registry}/archaic"),
        &format!("{registry}/base@{pin}"),
        auth,
        true,
        b"glue".to_vec(),
    );
    let image = r.unwrap().push(&facts(b"x", 'a'), b"x").await;
    assert!(
        image
            .unwrap()
            .contains("/archaic/glue-reading-vote@sha256:")
    );
}
