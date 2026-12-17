//! The one JPEG setting for every crop the engine sends to a service.
//!
//! Models are trained and evaluated on images Pillow encoded: 4:2:0 chroma subsampling, and
//! `save(quality=92)` for the layout service. The `image` crate's encoder writes 4:4:4, so the
//! model would see different bytes than in the reference pipeline.
use image::RgbImage;
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};

/// Quality of every JPEG crop (the layout call's `quality=92`; Pillow's own default is 75).
pub const QUALITY: u8 = 92;
/// Chroma subsampling of every JPEG crop: 4:2:0, Pillow's default.
pub const SAMPLING: SamplingFactor = SamplingFactor::F_2_2;

pub fn encode(im: &RgbImage) -> Result<Vec<u8>, String> {
    let (w, h) = (u16::try_from(im.width()), u16::try_from(im.height()));
    let (w, h) = w.ok().zip(h.ok()).ok_or("crop too large for a JPEG")?;
    let mut out = vec![];
    let mut e = Encoder::new(&mut out, QUALITY);
    e.set_sampling_factor(SAMPLING);
    e.encode(im.as_raw(), w, h, ColorType::Rgb)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (component id, sampling byte) of each SOF0 component.
    pub fn sof_sampling(jpg: &[u8]) -> Vec<(u8, u8)> {
        let mut i = 2;
        while i + 4 < jpg.len() {
            assert_eq!(jpg[i], 0xff);
            let (m, len) = (
                jpg[i + 1],
                usize::from(jpg[i + 2]) << 8 | usize::from(jpg[i + 3]),
            );
            if m == 0xc0 || m == 0xc2 {
                let n = usize::from(jpg[i + 9]);
                return (0..n)
                    .map(|c| (jpg[i + 10 + 3 * c], jpg[i + 11 + 3 * c]))
                    .collect();
            }
            i += 2 + len;
        }
        panic!("no SOF");
    }

    #[test]
    fn crops_are_420() {
        let im = RgbImage::from_fn(33, 17, |x, y| image::Rgb([x as u8 * 7, y as u8 * 13, 90]));
        let jpg = encode(&im).unwrap();
        assert_eq!(&jpg[..2], [0xff, 0xd8]);
        let s: Vec<u8> = sof_sampling(&jpg).iter().map(|c| c.1).collect();
        assert_eq!(s, [0x22, 0x11, 0x11], "Y 2x2, Cb 1x1, Cr 1x1");
        assert_eq!(
            image::load_from_memory(&jpg)
                .unwrap()
                .to_rgb8()
                .dimensions(),
            (33, 17)
        );
    }
}
