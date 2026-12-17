use archaic_recipes_core::LayoutClient;
use archaic_recipes_run::layout_http::HttpLayout;
use axum::{Router, body::Bytes, http::HeaderMap, routing::post};
use image::{DynamicImage, RgbImage};

#[tokio::test(flavor = "multi_thread")]
async fn posts_a_jpeg_crop_and_reads_regions() {
    let app = Router::new().route(
        "/page",
        post(|h: HeaderMap, body: Bytes| async move {
            assert_eq!(h["content-type"], "application/octet-stream");
            assert_eq!(h["x-page-id"], "layout");
            assert_eq!(&body[..2], [0xff, 0xd8], "a JPEG");
            let sof = body.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
            assert_eq!(body[sof + 11], 0x22, "4:2:0: luma sampled 2x2");
            axum::Json(serde_json::json!({"regions": [{"label": "text", "score": 0.9, "bbox": [1.5, 2.0, 30.0, 40.0]}]}))
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let c = HttpLayout::new(&url, reqwest::Client::new());
    let crop = DynamicImage::ImageRgb8(RgbImage::new(64, 48));
    let regs = tokio::task::spawn_blocking(move || c.regions(&crop, (0, 0)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (regs[0].label.as_str(), regs[0].bbox),
        ("text", [1.5, 2.0, 30.0, 40.0])
    );
    let down = HttpLayout::new("http://127.0.0.1:9/", reqwest::Client::new());
    let crop = DynamicImage::ImageRgb8(RgbImage::new(8, 8));
    assert!(
        tokio::task::spawn_blocking(move || down.regions(&crop, (0, 0)))
            .await
            .unwrap()
            .is_err()
    );
}
