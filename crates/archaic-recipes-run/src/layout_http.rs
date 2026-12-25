//! The layout client: posts the JPEG crop to the PP-DocLayout service.
use crate::service::Pool;
use archaic_recipes_core::{LayoutClient, Region};
use image::DynamicImage;
use std::time::Duration;

#[derive(Clone)]
pub struct HttpLayout {
    pool: Pool,
    client: reqwest::Client,
    rt: tokio::runtime::Handle,
}

impl HttpLayout {
    /// `client` is the run's shared one. `base` is the layout service root (`LAYOUT_URL`); the crop goes to `<base>/page`. Must be built inside the runtime (the transform runs
    /// on the blocking pool, so `regions` can block on it).
    pub fn new(base: &str, client: reqwest::Client) -> Self {
        let pool = Pool::single(base).unwrap_or_else(|e| panic!("layout url {base:?}: {e}"));
        Self::with_pool(pool, client)
    }

    /// Several servers: the crop goes to the one with the fewest calls in flight, and to another if that one fails.
    pub fn with_pool(pool: Pool, client: reqwest::Client) -> Self {
        HttpLayout {
            pool,
            client,
            rt: tokio::runtime::Handle::current(),
        }
    }
}

impl LayoutClient for HttpLayout {
    fn regions(&self, crop: &DynamicImage, _origin: (u32, u32)) -> Result<Vec<Region>, String> {
        let jpg = crate::jpeg::encode(&crop.to_rgb8())?;
        self.rt.block_on(async {
            let (mut tried, mut last) = (vec![], "no layout server".to_string());
            while let Some(lease) = self.pool.pick(&tried) {
                let url = format!("{}/page", lease.url.as_str().trim_end_matches('/'));
                let r = self
                    .client
                    .post(&url)
                    .header("Content-Type", "application/octet-stream")
                    .header("X-Page-Id", "layout")
                    .timeout(Duration::from_secs(120))
                    .body(jpg.clone())
                    .send()
                    .await
                    .and_then(|r| r.error_for_status());
                match r {
                    Ok(r) => {
                        let limit = &self.pool.answer;
                        let read = async {
                            let body = limit.read(r).await.map_err(|(e, _)| e)?;
                            let j = limit.json(&body).map_err(|(e, _)| e)?;
                            serde_json::from_value(j["regions"].clone())
                                .map_err(|e| format!("no `regions`: {e}"))
                        };
                        let got = read.await;
                        lease.ended(&got);
                        return got;
                    }
                    Err(e) => {
                        lease.ended(&Err::<(), _>(()));
                        last = e.to_string();
                        tried.push(lease.index);
                    }
                }
            }
            Err(last)
        })
    }
}
