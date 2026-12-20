//! The one JPEG setting for every crop the engine sends to a service.
//!
//! Models are trained and evaluated on images Pillow encoded: 4:2:0 chroma subsampling, and
//! `save(quality=92)` for the layout service. The `image` crate's encoder writes 4:4:4, so the
//! model would see different bytes than in the reference pipeline.
use image::{GrayImage, RgbImage};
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

/// Decode as Pillow does (libjpeg defaults: ISLOW IDCT, fancy upsampling), so pixels equal `Image.open(..).convert("RGB")`.
/// A grey JPEG comes back as grey replicated to RGB, as Pillow converts it.
pub fn decode(bytes: &[u8]) -> Result<RgbImage, String> {
    // mozjpeg-sys raises libjpeg errors as unwinding panics, so a bad file is caught here.
    std::panic::catch_unwind(|| -> Result<RgbImage, String> {
        let mut d = mozjpeg::Decompress::new_mem(bytes)
            .map_err(|e| e.to_string())?
            .rgb()
            .map_err(|e| e.to_string())?;
        let (w, h) = (d.width(), d.height());
        let px = d.read_scanlines::<[u8; 3]>().map_err(|e| e.to_string())?;
        RgbImage::from_raw(w as u32, h as u32, px.into_iter().flatten().collect())
            .ok_or_else(|| "JPEG size mismatch".to_string())
    })
    .map_err(|_| "corrupt JPEG".to_string())?
}

/// `Image.open(..).convert("L")`: libjpeg's RGB, then Pillow's integer luma `(19595 R + 38470 G + 7471 B + 0x8000) >> 16`.
pub fn decode_gray(bytes: &[u8]) -> Result<GrayImage, String> {
    let rgb = decode(bytes)?;
    let luma = rgb
        .pixels()
        .map(|p| {
            ((19595 * u32::from(p[0]) + 38470 * u32::from(p[1]) + 7471 * u32::from(p[2]) + 0x8000)
                >> 16) as u8
        })
        .collect();
    GrayImage::from_raw(rgb.width(), rgb.height(), luma)
        .ok_or_else(|| "JPEG size mismatch".to_string())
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
