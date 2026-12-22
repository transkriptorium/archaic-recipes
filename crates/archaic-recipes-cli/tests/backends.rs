//! SFTP and mixed backends against real servers: an SFTP round trip with a pinned host key, a wrong host key refused, SFTP to S3 and S3 to a local folder with a different account on each side.
//! Set SFTP_TEST_ENDPOINT (host:port), SFTP_TEST_USER, SFTP_TEST_ROOT (a writable folder on the server), SFTP_TEST_KEY, SFTP_TEST_KNOWN_HOSTS (pins the server) and SFTP_TEST_KNOWN_HOSTS_WRONG (pins another key for it). The mixed test also needs S3_TEST_ENDPOINT, S3_TEST_BUCKET and the MinIO keys in MINIO_TEST_KEY / MINIO_TEST_SECRET.
//! Without them a test prints SKIPPED, and fails under CI.
mod common;
use axum::{Router, response::IntoResponse};
use opendal::{Operator, services};
use serde_json::{Value, json};
use std::process::Output;

const PERO: &str = include_str!("data/sample.pero.xml");
const RECIPE: &str = "name: t\nversion: 1\nstandalone: true\nmeter: page\ninputs:\n  - {name: pages, type: image}\noutputs:\n  - {name: alto, type: alto, wire: merge.alto}\nnodes:\n  - {id: layout, service: layout, path: /l, retries: 0, inputs: {image: input.pages}, outputs: {regions: layout}}\n  - {id: pero, service: pero, path: /p, retries: 0, inputs: {image: input.pages}, outputs: {pero: pero_result}}\n  - {id: merge, name: pero.to_doc, inputs: {pero: pero.pero}, outputs: {alto: alto}}\n";

fn jpeg() -> Vec<u8> {
    let mut b = std::io::Cursor::new(vec![]);
    image::RgbImage::new(64, 64)
        .write_to(&mut b, image::ImageFormat::Jpeg)
        .unwrap();
    b.into_inner()
}

async fn mock() -> String {
    let app = Router::new().fallback(|uri: axum::http::Uri| async move {
        axum::Json(if uri.path() == "/l" {
            json!({"regions": []})
        } else {
            json!({"alto": PERO, "W": 64, "H": 64, "ids": ["L0", "L1", "L2"], "raw": {"L0": "a", "L1": "b", "L2": "c"}})
        })
        .into_response()
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

fn env(names: &[&str]) -> Option<Vec<String>> {
    let v: Option<Vec<String>> = names.iter().map(|n| std::env::var(n).ok()).collect();
    if v.is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "{names:?} are not all set but CI is set"
        );
        eprintln!("SKIPPED backends: {names:?} are not all set");
    }
    v
}

struct Sftp {
    endpoint: String,
    user: String,
    root: String,
    key: String,
    known: String,
    wrong: String,
}

fn sftp_env() -> Option<Sftp> {
    let v = env(&[
        "SFTP_TEST_ENDPOINT",
        "SFTP_TEST_USER",
        "SFTP_TEST_ROOT",
        "SFTP_TEST_KEY",
        "SFTP_TEST_KNOWN_HOSTS",
        "SFTP_TEST_KNOWN_HOSTS_WRONG",
    ])?;
    let mut v = v.into_iter();
    let mut n = || v.next().unwrap();
    Some(Sftp {
        endpoint: n(),
        user: n(),
        root: n(),
        key: n(),
        known: n(),
        wrong: n(),
    })
}

/// A writer onto the server that is not under test (host key accepted: it only seeds and reads back).
fn sftp_op(s: &Sftp, base: &str) -> Operator {
    Operator::new(
        services::Sftp::default()
            .endpoint(&format!("ssh://{}@{}", s.user, s.endpoint))
            .root(&format!("{}/{base}", s.root))
            .key(&s.key)
            .known_hosts_strategy("accept"),
    )
    .unwrap()
}

fn run(recipe_dir: &std::path::Path, input: &str, out: &str, envs: &[(&str, &str)]) -> Output {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_archaic-recipes"));
    c.args([
        "run",
        recipe_dir.join("recipe.yaml").to_str().unwrap(),
        "--input",
        input,
        "--out",
        out,
        "--services",
        recipe_dir.join("services.yaml").to_str().unwrap(),
    ]);
    for (k, v) in envs {
        c.env(k, v);
    }
    c.output().unwrap()
}

async fn workdir() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ar-backends-{}-{}", std::process::id(), rand_id()));
    std::fs::create_dir_all(&d).unwrap();
    let url = mock().await;
    std::fs::write(d.join("recipe.yaml"), RECIPE).unwrap();
    std::fs::write(
        d.join("services.yaml"),
        format!("layout: {url}\npero: {url}\n"),
    )
    .unwrap();
    d
}

fn rand_id() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn summary(b: Vec<u8>) -> (Value, Value) {
    let s: Value = serde_json::from_slice(&b).unwrap();
    (s["pages_ok"].clone(), s["skipped"].clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_round_trip_resume_and_pinned_host_key() {
    let Some(s) = sftp_env() else { return };
    let base = format!("it-{}", rand_id());
    let op = sftp_op(&s, &base);
    for n in ["in/p1.jpg", "in/p2.jpg"] {
        op.write(n, jpeg()).await.unwrap();
    }
    let d = workdir().await;
    let url = |p: &str| format!("sftp://{}@{}{}/{base}/{p}", s.user, s.endpoint, s.root);
    let good = [
        ("SFTP_KEY", s.key.as_str()),
        ("SFTP_KNOWN_HOSTS", s.known.as_str()),
    ];
    let o = run(&d, &url("in"), &url("out"), &good);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(op.exists("out/p1.alto.xml").await.unwrap());
    assert!(
        !op.exists("out/p1.alto.xml.part").await.unwrap(),
        "staging file left"
    );
    let (ok, skipped) = summary(op.read("out/summary.json").await.unwrap().to_vec());
    assert_eq!((ok, skipped), (json!(2), json!(0)));
    let o = run(&d, &url("in"), &url("out"), &good);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let (ok, skipped) = summary(op.read("out/summary.json").await.unwrap().to_vec());
    assert_eq!((ok, skipped), (json!(0), json!(2)));
    // a host key that is not the pinned one refuses the run, and nothing is written
    let bad = [
        ("SFTP_KEY", s.key.as_str()),
        ("SFTP_KNOWN_HOSTS", s.wrong.as_str()),
    ];
    let o = run(&d, &url("in"), &url("out2"), &bad);
    let err = String::from_utf8_lossy(&o.stderr).to_lowercase();
    assert!(!o.status.success() && err.contains("host key"), "{err}");
    assert!(!op.exists("out2/summary.json").await.unwrap());
    // no known_hosts at all: no trust on first use
    let o = run(
        &d,
        &url("in"),
        &url("out2"),
        &[("SFTP_KEY", s.key.as_str())],
    );
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("SFTP_KNOWN_HOSTS"));
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_backends_use_a_different_account_on_each_side() {
    let Some(s) = sftp_env() else { return };
    let Some(m) = env(&[
        "S3_TEST_ENDPOINT",
        "S3_TEST_BUCKET",
        "MINIO_TEST_KEY",
        "MINIO_TEST_SECRET",
    ]) else {
        return;
    };
    let (endpoint, bucket, key, secret) = (&m[0], &m[1], &m[2], &m[3]);
    let base = format!("mix-{}", rand_id());
    let d = workdir().await;
    // the plain AWS_* variables are wrong on purpose: only the ARCHAIC_IN_/ARCHAIC_OUT_ ones are right
    let wrong = [
        ("AWS_ACCESS_KEY_ID", "nobody"),
        ("AWS_SECRET_ACCESS_KEY", "nothing"),
    ];
    let s3 = Operator::new(
        services::S3::default()
            .bucket(bucket)
            .root(&format!("/{base}"))
            .endpoint(endpoint)
            .region("us-east-1")
            .access_key_id(key)
            .secret_access_key(secret),
    )
    .unwrap();
    // sftp in, s3 out
    let sf = sftp_op(&s, &base);
    sf.write("in/a.jpg", jpeg()).await.unwrap();
    let mut envs = wrong.to_vec();
    envs.extend([
        ("ARCHAIC_IN_SFTP_KEY", s.key.as_str()),
        ("ARCHAIC_IN_SFTP_KNOWN_HOSTS", s.known.as_str()),
        ("ARCHAIC_OUT_AWS_ACCESS_KEY_ID", key),
        ("ARCHAIC_OUT_AWS_SECRET_ACCESS_KEY", secret),
        ("ARCHAIC_OUT_AWS_ENDPOINT_URL", endpoint),
    ]);
    let input = format!("sftp://{}@{}{}/{base}/in", s.user, s.endpoint, s.root);
    let o = run(&d, &input, &format!("s3://{bucket}/{base}/out"), &envs);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(s3.exists("out/a.alto.xml").await.unwrap());
    // s3 in, local out
    s3.write("in/b.jpg", jpeg()).await.unwrap();
    let mut envs = wrong.to_vec();
    envs.extend([
        ("ARCHAIC_IN_AWS_ACCESS_KEY_ID", key.as_str()),
        ("ARCHAIC_IN_AWS_SECRET_ACCESS_KEY", secret),
        ("ARCHAIC_IN_AWS_ENDPOINT_URL", endpoint),
    ]);
    let out = d.join("local-out");
    let o = run(
        &d,
        &format!("s3://{bucket}/{base}/in"),
        out.to_str().unwrap(),
        &envs,
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(out.join("b.alto.xml").exists());
    // with only the wrong plain credentials the same run is refused
    let o = run(
        &d,
        &format!("s3://{bucket}/{base}/in"),
        out.to_str().unwrap(),
        &[("AWS_ENDPOINT_URL", endpoint), wrong[0], wrong[1]],
    );
    assert!(!o.status.success());
    s3.delete_with("/").recursive(true).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn files_go_to_sftp_and_back() {
    let Some(s) = sftp_env() else { return };
    let base = format!("files-{}", rand_id());
    let op = sftp_op(&s, &base);
    let at = |p: &str| format!("sftp://{}@{}{}/{base}/{p}", s.user, s.endpoint, s.root);
    let envs = [
        ("SFTP_KEY", s.key.as_str()),
        ("SFTP_KNOWN_HOSTS", s.known.as_str()),
    ];
    common::files_on_a_store(&op, &at("in"), &at("out"), &envs).await;
    // the folder goes with the last of its files
    op.delete("out/p1/t2.png").await.unwrap();
    op.write("out/p1.note.txt/x", "in the way").await.unwrap();
    let r = std::env::temp_dir().join(format!("ar-sftp-{base}.yaml"));
    let note = ", {name: note, type: text, wire: n.note}";
    let node =
        "  - {id: n, name: test.note, inputs: {image: input.image}, outputs: {note: text}}\n";
    std::fs::write(&r, common::recipe("{}", note, node)).unwrap();
    let o = common::cli(
        &[
            "run",
            r.to_str().unwrap(),
            "--input",
            &at("in"),
            "--out",
            &at("out"),
        ],
        &envs,
    );
    assert_eq!(o.status.code(), Some(1));
    assert!(
        !op.exists("out/p1/").await.unwrap(),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    std::fs::remove_file(&r).unwrap();
}
