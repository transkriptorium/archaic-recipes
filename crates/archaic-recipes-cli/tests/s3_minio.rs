//! s3 input prefix to s3 output prefix against a real MinIO, then a rerun that must skip every page.
//! Set S3_TEST_ENDPOINT (e.g. http://127.0.0.1:9000), S3_TEST_BUCKET (it must exist), AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY. Without them the test prints SKIPPED, and fails under CI.
mod common;
use axum::{Router, response::IntoResponse};
use opendal::{Operator, services::S3};
use serde_json::{Value, json};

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

fn run(args: &[&str], endpoint: &str) {
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_archaic-recipes"))
        .args(args)
        .env("AWS_ENDPOINT_URL", endpoint)
        .env("AWS_REGION", "us-east-1")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

#[tokio::test(flavor = "multi_thread")]
async fn s3_to_s3_run_then_resume() {
    let (Ok(endpoint), Ok(bucket)) = (
        std::env::var("S3_TEST_ENDPOINT"),
        std::env::var("S3_TEST_BUCKET"),
    ) else {
        assert!(
            std::env::var_os("CI").is_none(),
            "S3_TEST_ENDPOINT is not set but CI is set"
        );
        eprintln!("SKIPPED s3 minio: S3_TEST_ENDPOINT and S3_TEST_BUCKET are not set");
        return;
    };
    let base = format!("it-{}-{}", std::process::id(), std::process::id() ^ 0x5a5a);
    let op = Operator::new(
        S3::default()
            .bucket(&bucket)
            .root(&format!("/{base}"))
            .endpoint(&endpoint)
            .region("us-east-1"),
    )
    .unwrap();
    for n in ["in/p1.jpg", "in/p2.jpg", "in/página-ñ.jpg"] {
        op.write(n, jpeg()).await.unwrap();
    }
    let d = std::env::temp_dir().join(format!("ar-minio-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let url = mock().await;
    std::fs::write(d.join("recipe.yaml"), RECIPE).unwrap();
    std::fs::write(
        d.join("services.yaml"),
        format!("layout: {url}\npero: {url}\n"),
    )
    .unwrap();
    let (input, out) = (
        format!("s3://{bucket}/{base}/in"),
        format!("s3://{bucket}/{base}/out"),
    );
    let (recipe, services) = (d.join("recipe.yaml"), d.join("services.yaml"));
    let args = [
        "run",
        recipe.to_str().unwrap(),
        "--input",
        &input,
        "--out",
        &out,
        "--services",
        services.to_str().unwrap(),
    ];
    let summary = |op: &Operator| {
        let op = op.clone();
        async move {
            let b = op.read("out/summary.json").await.unwrap().to_vec();
            serde_json::from_slice::<Value>(&b).unwrap()
        }
    };
    run(&args, &endpoint);
    for n in [
        "out/p1.alto.xml",
        "out/p2.alto.xml",
        "out/página-ñ.alto.xml",
    ] {
        assert!(op.exists(n).await.unwrap(), "{n}");
    }
    let s = summary(&op).await;
    assert_eq!(
        (s["pages_ok"].clone(), s["skipped"].clone()),
        (json!(3), json!(0))
    );
    run(&args, &endpoint);
    let s = summary(&op).await;
    assert_eq!(
        (s["pages_ok"].clone(), s["skipped"].clone()),
        (json!(0), json!(3))
    );
    // one object as `--input` is one page
    let (one_in, one_out) = (
        format!("{input}/p1.jpg"),
        format!("s3://{bucket}/{base}/one"),
    );
    let mut a = args.to_vec();
    (a[3], a[5]) = (&one_in, &one_out);
    run(&a, &endpoint);
    assert!(op.exists("one/p1.alto.xml").await.unwrap());
    assert!(!op.exists("one/p2.alto.xml").await.unwrap());
    op.delete_with("/").recursive(true).await.unwrap(); // leave the bucket as found
}

#[tokio::test(flavor = "multi_thread")]
async fn files_go_to_s3_and_back() {
    let (Ok(endpoint), Ok(bucket)) = (
        std::env::var("S3_TEST_ENDPOINT"),
        std::env::var("S3_TEST_BUCKET"),
    ) else {
        assert!(
            std::env::var_os("CI").is_none(),
            "no S3_TEST_ENDPOINT but CI is set"
        );
        eprintln!("SKIPPED s3 files: S3_TEST_ENDPOINT and S3_TEST_BUCKET are not set");
        return;
    };
    let base = format!("files-{}", std::process::id());
    let s3 = S3::default().bucket(&bucket).root(&format!("/{base}"));
    // a kept connection may have died while the CLI ran
    let op = Operator::new(s3.endpoint(&endpoint).region("us-east-1"))
        .unwrap()
        .layer(opendal::layers::RetryLayer::new());
    let at = |p: &str| format!("s3://{bucket}/{base}/{p}");
    let envs = [
        ("AWS_ENDPOINT_URL", endpoint.as_str()),
        ("AWS_REGION", "us-east-1"),
    ];
    common::files_on_a_store(&op, &at("in"), &at("out"), &envs).await;
    op.delete_with("/").recursive(true).await.unwrap();
}
