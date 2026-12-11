//! Pillow's two-pass convolution resize, mirroring Pillow 12.3.0 `src/libImaging/Resample.c`
//! (`precompute_coeffs`, `normalize_coeffs_8bpc`, `ImagingResampleHorizontal_8bpc`/`Vertical_8bpc`,
//! `ImagingResampleInner`) for 8-bit 3-band images and the whole-image box.
use image::RgbImage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Bicubic,
    Lanczos,
}

const PRECISION_BITS: u32 = 32 - 8 - 2;

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        let x = x * std::f64::consts::PI;
        x.sin() / x
    }
}

impl Filter {
    fn support(self) -> f64 {
        match self {
            Filter::Bicubic => 2.0,
            Filter::Lanczos => 3.0,
        }
    }
    fn at(self, x: f64) -> f64 {
        match self {
            Filter::Bicubic => {
                const A: f64 = -0.5;
                let x = x.abs();
                if x < 1.0 {
                    ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0
                } else if x < 2.0 {
                    (((x - 5.0) * x + 8.0) * x - 4.0) * A
                } else {
                    0.0
                }
            }
            Filter::Lanczos => {
                if (-3.0..3.0).contains(&x) {
                    sinc(x) * sinc(x / 3.0)
                } else {
                    0.0
                }
            }
        }
    }
}

/// Per output index: (first input index, count) and the `ksize` fixed-point coefficients.
struct Coeffs {
    ksize: usize,
    bounds: Vec<(usize, usize)>,
    kk: Vec<i32>,
}

fn precompute(in_size: usize, out_size: usize, f: Filter) -> Coeffs {
    let scale = in_size as f64 / out_size as f64; // box = (0, size): in1 - in0 = in_size
    let filterscale = scale.max(1.0);
    let support = f.support() * filterscale;
    let ksize = support.ceil() as usize * 2 + 1;
    let mut bounds = Vec::with_capacity(out_size);
    let mut kk = vec![0i32; out_size * ksize];
    for xx in 0..out_size {
        let center = (xx as f64 + 0.5) * scale;
        let ss = 1.0 / filterscale;
        let xmin = ((center - support + 0.5) as i64).max(0); // C `(int)` truncates
        let xmax = ((center + support + 0.5) as i64).min(in_size as i64) - xmin;
        let (xmin, xmax) = (xmin as usize, xmax.max(0) as usize);
        let mut k: Vec<f64> = (0..xmax)
            .map(|x| f.at((x as f64 + xmin as f64 - center + 0.5) * ss))
            .collect();
        let ww: f64 = k.iter().sum();
        if ww != 0.0 {
            k.iter_mut().for_each(|v| *v /= ww);
        }
        for (x, v) in k.iter().enumerate() {
            let s = v * f64::from(1u32 << PRECISION_BITS);
            kk[xx * ksize + x] = if *v < 0.0 {
                (-0.5 + s) as i32
            } else {
                (0.5 + s) as i32
            };
        }
        bounds.push((xmin, xmax));
    }
    Coeffs { ksize, bounds, kk }
}

fn clip8(v: i32) -> u8 {
    (v >> PRECISION_BITS).clamp(0, 255) as u8
}

/// One pass along rows (`horizontal`) or columns of a 3-channel buffer `src` (w x h).
fn pass(src: &[u8], w: usize, h: usize, c: &Coeffs, out_n: usize, horizontal: bool) -> Vec<u8> {
    let (ow, oh) = if horizontal { (out_n, h) } else { (w, out_n) };
    let mut out = vec![0u8; ow * oh * 3];
    for y in 0..oh {
        for x in 0..ow {
            let (i, line) = if horizontal { (x, y) } else { (y, x) };
            let (min, n) = c.bounds[i];
            let k = &c.kk[i * c.ksize..i * c.ksize + n];
            for ch in 0..3 {
                let mut ss = 1i32 << (PRECISION_BITS - 1);
                for (j, kj) in k.iter().enumerate() {
                    let p = if horizontal {
                        (line * w + min + j) * 3 + ch
                    } else {
                        ((min + j) * w + line) * 3 + ch
                    };
                    ss += i32::from(src[p]) * kj;
                }
                out[(y * ow + x) * 3 + ch] = clip8(ss);
            }
        }
    }
    out
}

/// `Image.resize((w, h), filter)` of an RGB image (Pillow's default `reducing_gap=None`).
/// `None` where Pillow raises: a zero-sized target.
pub fn resize(im: &RgbImage, w: u32, h: u32, f: Filter) -> Option<RgbImage> {
    if w == 0 || h == 0 {
        return None;
    }
    if im.width() == 0 || im.height() == 0 {
        return Some(RgbImage::new(w, h)); // Pillow fills an empty source with black
    }
    let (iw, ih) = (im.width() as usize, im.height() as usize);
    let (w, h) = (w as usize, h as usize);
    if ih > iw * 100 && h < ih {
        // Pillow 12: a very tall image shrinks vertically first (Image.resize), then horizontally
        return core(&core(im, iw as u32, h as u32, f)?, w as u32, h as u32, f);
    }
    core(im, w as u32, h as u32, f)
}

/// `Image.core.resize` (`ImagingResample`) over the whole image.
fn core(im: &RgbImage, w: u32, h: u32, f: Filter) -> Option<RgbImage> {
    if w == 0 || h == 0 {
        return None;
    }
    if im.width() == 0 || im.height() == 0 {
        return Some(RgbImage::new(w, h));
    }
    let (iw, ih) = (im.width() as usize, im.height() as usize);
    let (w, h) = (w as usize, h as usize);
    let (need_h, need_v) = (w != iw, h != ih);
    let ch = precompute(iw, w, f);
    let cv = precompute(ih, h, f);
    let first = cv.bounds[0].0;
    let last = cv.bounds[h - 1].0 + cv.bounds[h - 1].1;
    let mut cur = im.as_raw().clone();
    let (mut cw, mut chh) = (iw, ih);
    let mut cv = cv;
    if need_h {
        for b in &mut cv.bounds {
            b.0 -= first;
        }
        // only the source rows the vertical pass reads are filtered
        let rows = &cur[first * iw * 3..last * iw * 3];
        cur = pass(rows, iw, last - first, &ch, w, true);
        (cw, chh) = (w, last - first);
    }
    if need_v {
        cur = pass(&cur, cw, chh, &cv, h, false);
        chh = h;
    }
    Some(RgbImage::from_raw(cw as u32, chh as u32, cur).expect("size"))
}
