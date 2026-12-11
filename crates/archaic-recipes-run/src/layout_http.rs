//! The tier-2 layout client of `layout_fix`: posts the JPEG crop to the PP-DocLayout service, as `layout_fix.layout_client` does.
use archaic_recipes_transforms::{LayoutClient, Region};
use image::{DynamicImage, codecs::jpeg::JpegEncoder};
use std::time::Duration;

#[derive(Clone)]
pub struct HttpLayout {
    url: String,
    client: reqwest::Client,
    rt: tokio::runtime::Handle,
}

impl HttpLayout {
    /// `client` is the run's shared one. `base` is the layout service root (`LAYOUT_URL`); the crop goes to `<base>/page`. Must be built inside the runtime (the transform runs
    /// on the blocking pool, so `regions` can block on it).
    pub fn new(base: &str, client: reqwest::Client) -> Self {
        HttpLayout {
            url: format!("{}/page", base.trim_end_matches('/')),
            client,
            rt: tokio::runtime::Handle::current(),
        }
    }
}

impl LayoutClient for HttpLayout {
    fn regions(&self, crop: &DynamicImage, _origin: (u32, u32)) -> Result<Vec<Region>, String> {
        let mut jpg = vec![];
        // shortcut: PIL's `save(quality=92)` writes 4:2:0 chroma, the image crate's encoder has no subsampling option (4:4:4); the service decodes either, upgrade if its answers ever depend on it.
        JpegEncoder::new_with_quality(&mut jpg, 92)
            .encode_image(&crop.to_rgb8())
            .map_err(|e| e.to_string())?;
        self.rt.block_on(async {
            let r = self
                .client
                .post(&self.url)
                .header("Content-Type", "application/octet-stream")
                .header("X-Page-Id", "layout_fix")
                .timeout(Duration::from_secs(120))
                .body(jpg)
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|e| e.to_string())?;
            let j: serde_json::Value = r.json().await.map_err(|e| e.to_string())?;
            serde_json::from_value(j["regions"].clone()).map_err(|e| format!("no `regions`: {e}"))
        })
    }
}
