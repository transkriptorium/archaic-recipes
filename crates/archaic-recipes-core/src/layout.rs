//! The layout seam: what the layout service returns and the client trait the HTTP client implements.
use image::DynamicImage;
use serde::Deserialize;

/// One PP-DocLayout region of the whole page (f32, as the merge reads it).
#[derive(Debug, Clone, Deserialize)]
pub struct LayoutRegion {
    pub label: String,
    pub score: f32,
    pub bbox: [f32; 4],
}

/// One PP-DocLayout region of a crop (f64: the service's JSON numbers, as Python reads them).
#[derive(Debug, Clone, Deserialize)]
pub struct Region {
    pub label: String,
    #[serde(default)]
    pub score: f64,
    pub bbox: [f64; 4],
}

/// The layout service. `origin` is the crop's top-left corner in page pixels (the HTTP client ignores it; the replay client checks it).
pub trait LayoutClient: Send + Sync {
    fn regions(&self, crop: &DynamicImage, origin: (u32, u32)) -> Result<Vec<Region>, String>;
}
