//! The OpenCV primitives the table pass uses, in pure Rust, matching OpenCV 4.13 (x86-64 wheel, AVX2 and FMA3 dispatch).
//! Each function names the OpenCV function it mirrors; the arithmetic follows the C++ (modules/imgproc) step for step,
//! because the pass thresholds on the results and a one-bit difference moves a rule or a word box.
use crate::TransformError;

/// A row-major single-channel plane.
#[derive(Clone, Debug, PartialEq)]
pub struct Img<T> {
    pub w: usize,
    pub h: usize,
    pub d: Vec<T>,
}

pub type Plane = Img<u8>;

impl<T: Copy + Default> Img<T> {
    pub fn new(w: usize, h: usize) -> Self {
        Img {
            w,
            h,
            d: vec![T::default(); w * h],
        }
    }
    pub fn from_raw(w: usize, h: usize, d: Vec<T>) -> Self {
        assert_eq!(d.len(), w * h);
        Img { w, h, d }
    }
    pub fn at(&self, x: usize, y: usize) -> T {
        self.d[y * self.w + x]
    }
}

// ---- cv::exp(softdouble) and getGaussianKernel (smooth.dispatch.cpp, softfloat.cpp) ----

const EXP_TAB: [u64; 64] = [
    0x3ff0000000000000,
    0x3ff02c9a3e778061,
    0x3ff059b0d3158574,
    0x3ff0874518759bc8,
    0x3ff0b5586cf9890f,
    0x3ff0e3ec32d3d1a2,
    0x3ff11301d0125b51,
    0x3ff1429aaea92de0,
    0x3ff172b83c7d517b,
    0x3ff1a35beb6fcb75,
    0x3ff1d4873168b9aa,
    0x3ff2063b88628cd6,
    0x3ff2387a6e756238,
    0x3ff26b4565e27cdd,
    0x3ff29e9df51fdee1,
    0x3ff2d285a6e4030b,
    0x3ff306fe0a31b715,
    0x3ff33c08b26416ff,
    0x3ff371a7373aa9cb,
    0x3ff3a7db34e59ff7,
    0x3ff3dea64c123422,
    0x3ff4160a21f72e2a,
    0x3ff44e086061892d,
    0x3ff486a2b5c13cd0,
    0x3ff4bfdad5362a27,
    0x3ff4f9b2769d2ca7,
    0x3ff5342b569d4f82,
    0x3ff56f4736b527da,
    0x3ff5ab07dd485429,
    0x3ff5e76f15ad2148,
    0x3ff6247eb03a5585,
    0x3ff6623882552225,
    0x3ff6a09e667f3bcd,
    0x3ff6dfb23c651a2f,
    0x3ff71f75e8ec5f74,
    0x3ff75feb564267c9,
    0x3ff7a11473eb0187,
    0x3ff7e2f336cf4e62,
    0x3ff82589994cce13,
    0x3ff868d99b4492ed,
    0x3ff8ace5422aa0db,
    0x3ff8f1ae99157736,
    0x3ff93737b0cdc5e5,
    0x3ff97d829fde4e50,
    0x3ff9c49182a3f090,
    0x3ffa0c667b5de565,
    0x3ffa5503b23e255d,
    0x3ffa9e6b5579fdbf,
    0x3ffae89f995ad3ad,
    0x3ffb33a2b84f15fb,
    0x3ffb7f76f2fb5e47,
    0x3ffbcc1e904bc1d2,
    0x3ffc199bdd85529c,
    0x3ffc67f12e57d14b,
    0x3ffcb720dcef9069,
    0x3ffd072d4a07897c,
    0x3ffd5818dcfba487,
    0x3ffda9e603db3285,
    0x3ffdfc97337b9b5f,
    0x3ffe502ee78b3ff6,
    0x3ffea4afa2a490da,
    0x3ffefa1bee615a27,
    0x3fff50765b6e4540,
    0x3fffa7c1819e90d8,
];

/// `f64_exp` of OpenCV's softfloat: a table plus a degree-5 polynomial, all IEEE operations, so plain f64 reproduces it.
fn cv_exp(x: f64) -> f64 {
    let b = f64::from_bits;
    let a0p = b(0x3f83ce0f3e46f431); // EXPPOLY_32F_A0
    let (a5, a4, a3, a2, a1, a0) = (
        1.0 / a0p,
        b(0x3fe62e42fefa39f1) / a0p,
        b(0x3fcebfbdff82a45a) / a0p,
        b(0x3fac6b08d81fec75) / a0p,
        b(0x3f83b2a72b4f3cd3) / a0p,
        b(0x3f55e7aa1566c2a4) / a0p,
    );
    let prescale = b(0x3ff71547652b82fe) * 64.0;
    let max_val = 3000.0 * 64.0;
    let mut x0 = if (x.to_bits() >> 52) & 0x7ff > 1023 + 10 {
        if x < 0.0 { -max_val } else { max_val }
    } else {
        x * prescale
    };
    let val0 = x0.round_ties_even() as i32;
    let t = ((val0 >> 6) + 1023).clamp(0, 2047);
    let buf = b((t as u64) << 52);
    x0 = (x0 - x0.round_ties_even()) * (1.0 / 64.0);
    buf * a0p
        * b(EXP_TAB[(val0 & 63) as usize])
        * (((((a0 * x0 + a1) * x0 + a2) * x0 + a3) * x0 + a4) * x0 + a5)
}

/// `getGaussianKernelBitExact(n, sigma = 0)`: the kernel `GaussianBlur(ksize = n, sigma = 0)` convolves with, as doubles.
pub fn gaussian_kernel(n: usize) -> Result<Vec<f64>, TransformError> {
    if n.is_multiple_of(2) {
        return Err(TransformError::Input(format!(
            "Gaussian kernel size {n} must be odd"
        )));
    }
    let fixed: Option<&[f64]> = match n {
        1 => Some(&[1.0]),
        3 => Some(&[0.25, 0.5, 0.25]),
        5 => Some(&[0.0625, 0.25, 0.375, 0.25, 0.0625]),
        7 => Some(&[
            0.03125, 0.109375, 0.21875, 0.28125, 0.21875, 0.109375, 0.03125,
        ]),
        9 => Some(&[
            4.0 / 256.0,
            13.0 / 256.0,
            30.0 / 256.0,
            51.0 / 256.0,
            60.0 / 256.0,
            51.0 / 256.0,
            30.0 / 256.0,
            13.0 / 256.0,
            4.0 / 256.0,
        ]),
        _ => None,
    };
    if let Some(f) = fixed {
        return Ok(f.to_vec());
    }
    let sigma = (n as f64).mul_add(
        f64::from_bits(0x3fc3333333333333),
        f64::from_bits(0x3fd6666666666666),
    );
    let scale2x = -0.125 / (sigma * sigma);
    let n2 = (n - 1) / 2;
    let mut values = vec![0.0f64; n2];
    let mut sum = 0.0f64;
    for (i, v) in values.iter_mut().enumerate() {
        let x = 1 - n as i64 + 2 * i as i64;
        *v = cv_exp((x * x) as f64 * scale2x);
        sum += *v;
    }
    sum *= 2.0;
    sum += 1.0;
    let mul1 = 1.0 / sum;
    let mut r = vec![0.0f64; n];
    for i in 0..n2 {
        r[i] = values[i] * mul1;
        r[n - 1 - i] = r[i];
    }
    r[n2] = mul1;
    Ok(r)
}

pub fn gaussian_kernel_f32(n: usize) -> Result<Vec<f32>, TransformError> {
    Ok(gaussian_kernel(n)?.into_iter().map(|v| v as f32).collect())
}

// ---- GaussianBlur on float32 (the separable filter of filter.simd.hpp) ----

/// Horizontal pass, `RowFilter<float, float, RowVec_32f>`: the first `w / 8 * 8` outputs are the AVX2 body (one FMA per tap, taps in
/// order); the rest is the scalar tail, which the compiler split three ways: groups of four contract every tap, single outputs only the
/// last `(n - 1) % 4` taps. (Measured against the wheel, see oracle/cvvec.py.)
fn row_pass(src: &[f32], w: usize, h: usize, k: &[f32], dst: &mut [f32]) {
    let n = k.len();
    let r = n / 2;
    let mut p = vec![0f32; w + n - 1];
    let fused_from = n - (n - 1) % 4;
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        for (i, v) in p.iter_mut().enumerate() {
            *v = row[(i as isize - r as isize).clamp(0, w as isize - 1) as usize];
        }
        let out = &mut dst[y * w..(y + 1) * w];
        let body = w / 8 * 8;
        let fused_end = body + (w - body) / 4 * 4;
        for (i, o) in out.iter_mut().enumerate() {
            let q = &p[i..i + n];
            let mut s = q[0] * k[0];
            if i < fused_end {
                for t in 1..n {
                    s = q[t].mul_add(k[t], s);
                }
            } else {
                for t in 1..n {
                    s = if t >= fused_from {
                        q[t].mul_add(k[t], s)
                    } else {
                        s + q[t] * k[t]
                    };
                }
            }
            *o = s;
        }
    }
}

/// Vertical pass, `SymmColumnFilter<Cast<float, float>, SymmColumnVec_32f>`: the body is FMA over the folded pairs, the tail plain.
fn col_pass(src: &[f32], w: usize, h: usize, k: &[f32], dst: &mut [f32]) {
    let r = k.len() / 2;
    let body = w / 8 * 8;
    let at = |y: isize, x: usize| src[y.clamp(0, h as isize - 1) as usize * w + x];
    for y in 0..h as isize {
        for x in 0..w {
            let mut s = at(y, x) * k[r];
            for j in 1..=r as isize {
                let pair = at(y + j, x) + at(y - j, x);
                s = if x < body {
                    pair.mul_add(k[r + j as usize], s)
                } else {
                    s + k[r + j as usize] * pair
                };
            }
            dst[y as usize * w + x] = s;
        }
    }
}

/// `cv::GaussianBlur(float32 plane, (n, n), 0, 0, BORDER_REPLICATE | BORDER_ISOLATED)` for odd `n >= 7` (the small kernels use another row filter).
pub fn gaussian_blur_f32(src: &Img<f32>, n: usize) -> Result<Img<f32>, TransformError> {
    if n < 7 || n.is_multiple_of(2) {
        return Err(TransformError::Input(format!(
            "adaptive threshold block size {n} is not supported: it must be odd and at least 7"
        )));
    }
    let k = gaussian_kernel_f32(n)?;
    let (w, h) = (src.w, src.h);
    let mut tmp = src.d.clone();
    // GaussianBlur shrinks the kernel along an axis of size 1
    if w > 1 {
        row_pass(&src.d, w, h, &k, &mut tmp);
    }
    let mut out = tmp.clone();
    if h > 1 {
        col_pass(&tmp, w, h, &k, &mut out);
    }
    Ok(Img::from_raw(w, h, out))
}

/// `cv2.adaptiveThreshold(g, 255, ADAPTIVE_THRESH_GAUSSIAN_C, THRESH_BINARY_INV, block, c)`: 255 where `g <= mean - floor(c)`,
/// the mean being the float Gaussian blur rounded to uint8.
pub fn adaptive_threshold_gaussian_inv(
    g: &Plane,
    block: usize,
    c: f64,
) -> Result<Plane, TransformError> {
    let f = Img::from_raw(g.w, g.h, g.d.iter().map(|&v| f32::from(v)).collect());
    let mean = gaussian_blur_f32(&f, block)?;
    let idelta = c.floor() as i32;
    Ok(Img::from_raw(
        g.w,
        g.h,
        g.d.iter()
            .zip(&mean.d)
            .map(|(&s, &m)| {
                let m = m.round_ties_even().clamp(0.0, 255.0) as i32;
                if i32::from(s) - m <= -idelta { 255 } else { 0 }
            })
            .collect(),
    ))
}

// ---- erode / dilate / morphologyEx with a rectangular all-ones kernel ----

/// Sliding extreme over `[i - a, i - a + k - 1]` clipped to the line (BORDER_CONSTANT with OpenCV's default value is neutral for it).
fn slide(line: &[u8], k: usize, is_min: bool) -> Vec<u8> {
    let a = k / 2;
    let n = line.len();
    let mut out = vec![0u8; n];
    let mut dq: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    let better = |x: u8, y: u8| if is_min { x <= y } else { x >= y };
    let mut next = 0usize; // next index to push
    for (i, o) in out.iter_mut().enumerate() {
        let hi = (i + k - a).min(n); // exclusive end: i - a + k
        while next < hi {
            while dq.back().is_some_and(|&b| better(line[next], line[b])) {
                dq.pop_back();
            }
            dq.push_back(next);
            next += 1;
        }
        let lo = i.saturating_sub(a);
        while dq.front().is_some_and(|&f| f < lo) {
            dq.pop_front();
        }
        *o = line[*dq.front().expect("window holds the pixel itself")];
    }
    out
}

fn morph(p: &Plane, kw: usize, kh: usize, is_min: bool) -> Plane {
    let mut tmp = p.clone();
    if kw > 1 {
        for y in 0..p.h {
            let r = slide(&p.d[y * p.w..(y + 1) * p.w], kw, is_min);
            tmp.d[y * p.w..(y + 1) * p.w].copy_from_slice(&r);
        }
    }
    let mut out = tmp.clone();
    if kh > 1 {
        let mut col = vec![0u8; p.h];
        for x in 0..p.w {
            for y in 0..p.h {
                col[y] = tmp.d[y * p.w + x];
            }
            let r = slide(&col, kh, is_min);
            for y in 0..p.h {
                out.d[y * p.w + x] = r[y];
            }
        }
    }
    out
}

/// `cv2.erode(p, np.ones((kh, kw), np.uint8))`.
pub fn erode(p: &Plane, kw: usize, kh: usize) -> Plane {
    morph(p, kw, kh, true)
}

/// `cv2.dilate(p, np.ones((kh, kw), np.uint8))`.
pub fn dilate(p: &Plane, kw: usize, kh: usize) -> Plane {
    morph(p, kw, kh, false)
}

/// `cv2.morphologyEx(p, MORPH_OPEN, np.ones((kh, kw), np.uint8))`.
pub fn morph_open(p: &Plane, kw: usize, kh: usize) -> Plane {
    dilate(&erode(p, kw, kh), kw, kh)
}

/// `cv2.morphologyEx(p, MORPH_CLOSE, np.ones((kh, kw), np.uint8))`.
pub fn morph_close(p: &Plane, kw: usize, kh: usize) -> Plane {
    erode(&dilate(p, kw, kh), kw, kh)
}

// ---- rotation and warpAffine ----

/// `cv2.getRotationMatrix2D(centre, angle, scale)`; OpenCV takes the centre as a `Point2f`, so it is rounded to f32 first.
pub fn rotation_matrix_2d(centre: (f64, f64), angle: f64, scale: f64) -> [[f64; 3]; 2] {
    let centre = (f64::from(centre.0 as f32), f64::from(centre.1 as f32));
    let a = angle * (std::f64::consts::PI / 180.0);
    let alpha = a.cos() * scale;
    let beta = a.sin() * scale;
    [
        [alpha, beta, (1.0 - alpha) * centre.0 - beta * centre.1],
        [-beta, alpha, beta * centre.0 + (1.0 - alpha) * centre.1],
    ]
}

/// `cv2.invertAffineTransform`.
pub fn invert_affine(m: &[[f64; 3]; 2]) -> [[f64; 3]; 2] {
    let d = m[0][0] * m[1][1] - m[0][1] * m[1][0];
    let d = if d != 0.0 { 1.0 / d } else { 0.0 };
    let (a11, a22) = (m[1][1] * d, m[0][0] * d);
    let (a12, a21) = (m[0][1] * (-d), m[1][0] * (-d));
    let b1 = -a11 * m[0][2] - a12 * m[1][2];
    let b2 = -a21 * m[0][2] - a22 * m[1][2];
    [[a11, a12, b1], [a21, a22, b2]]
}

/// `saturate_cast<int>(double)`: round half to even.
fn sat_i32(v: f64) -> i32 {
    v.round_ties_even().clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

/// `cv2.warpAffine(src, m, (w, h), flags=INTER_NEAREST)` (forward matrix, border value 0): the fixed-point `AB` form with 10 bits.
pub fn warp_affine_nearest<T: Copy + Default>(
    src: &Img<T>,
    m: &[[f64; 3]; 2],
    w: usize,
    h: usize,
) -> Img<T> {
    const AB_BITS: i32 = 10;
    const AB_SCALE: f64 = (1 << AB_BITS) as f64;
    let im = invert_affine(m);
    let round_delta = (1 << AB_BITS) / 2;
    let adelta: Vec<i32> = (0..w)
        .map(|x| sat_i32(im[0][0] * x as f64 * AB_SCALE))
        .collect();
    let bdelta: Vec<i32> = (0..w)
        .map(|x| sat_i32(im[1][0] * x as f64 * AB_SCALE))
        .collect();
    let mut out = Img::new(w, h);
    for y in 0..h {
        let x0 = sat_i32((im[0][1] * y as f64 + im[0][2]) * AB_SCALE).wrapping_add(round_delta);
        let y0 = sat_i32((im[1][1] * y as f64 + im[1][2]) * AB_SCALE).wrapping_add(round_delta);
        for x in 0..w {
            let sx =
                i32::from(((x0.wrapping_add(adelta[x])) >> AB_BITS).clamp(-32768, 32767) as i16);
            let sy =
                i32::from(((y0.wrapping_add(bdelta[x])) >> AB_BITS).clamp(-32768, 32767) as i16);
            if sx >= 0 && (sx as usize) < src.w && sy >= 0 && (sy as usize) < src.h {
                out.d[y * w + x] = src.d[sy as usize * src.w + sx as usize];
            }
        }
    }
    out
}

// ---- resize, INTER_AREA ----

/// `cv2.resize(p, (dw, dh), interpolation=INTER_AREA)` for a plane that shrinks along both axes (`ResizeArea_` with float weights;
/// whole-number factors take `resizeAreaFast`).
pub fn resize_area(p: &Plane, dw: usize, dh: usize) -> Result<Plane, TransformError> {
    if (dw, dh) == (p.w, p.h) {
        return Ok(p.clone());
    }
    if dw == 0 || dh == 0 || dw > p.w || dh > p.h {
        return Err(TransformError::Input(format!(
            "resize_area only shrinks: {}x{} to {dw}x{dh}",
            p.w, p.h
        )));
    }
    let (sx, sy) = (
        1.0 / (dw as f64 / p.w as f64),
        1.0 / (dh as f64 / p.h as f64),
    );
    let (isx, isy) = (sx.round_ties_even(), sy.round_ties_even());
    if (sx - isx).abs() < f64::EPSILON && (sy - isy).abs() < f64::EPSILON {
        let (bx, by) = (isx as usize, isy as usize);
        let scale = 1f32 / (bx * by) as f32;
        let mut out = Img::new(dw, dh);
        for y in 0..dh {
            for x in 0..dw {
                let mut s = 0u32;
                for j in 0..by {
                    for i in 0..bx {
                        s += u32::from(p.d[(y * by + j) * p.w + x * bx + i]);
                    }
                }
                out.d[y * dw + x] = if bx == 2 && by == 2 {
                    ((s + 2) >> 2) as u8
                } else {
                    (s as f32 * scale).round_ties_even().clamp(0.0, 255.0) as u8
                };
            }
        }
        return Ok(out);
    }
    let tab = |ssize: usize, dsize: usize, scale: f64| -> Vec<(usize, usize, f32)> {
        let mut t = vec![];
        for dx in 0..dsize {
            let fsx1 = dx as f64 * scale;
            let fsx2 = fsx1 + scale;
            let cell = scale.min(ssize as f64 - fsx1);
            let mut sx1 = fsx1.ceil() as i64;
            let mut sx2 = fsx2.floor() as i64;
            sx2 = sx2.min(ssize as i64 - 1);
            sx1 = sx1.min(sx2);
            if sx1 as f64 - fsx1 > 1e-3 {
                t.push((dx, (sx1 - 1) as usize, ((sx1 as f64 - fsx1) / cell) as f32));
            }
            for s in sx1..sx2 {
                t.push((dx, s as usize, (1.0 / cell) as f32));
            }
            if fsx2 - sx2 as f64 > 1e-3 {
                t.push((
                    dx,
                    sx2 as usize,
                    ((fsx2 - sx2 as f64).min(1.0).min(cell) / cell) as f32,
                ));
            }
        }
        t
    };
    let (xt, yt) = (tab(p.w, dw, sx), tab(p.h, dh, sy));
    let mut out = Img::new(dw, dh);
    let mut sum = vec![0f32; dw];
    let mut buf = vec![0f32; dw];
    let mut prev_dy = yt[0].0;
    let flush = |sum: &[f32], dy: usize, out: &mut Plane| {
        for (dx, &v) in sum.iter().enumerate() {
            out.d[dy * dw + dx] = v.round_ties_even().clamp(0.0, 255.0) as u8;
        }
    };
    for &(dy, sy_, beta) in &yt {
        buf.iter_mut().for_each(|b| *b = 0.0);
        let row = &p.d[sy_ * p.w..(sy_ + 1) * p.w];
        for &(dxn, si, alpha) in &xt {
            buf[dxn] += f32::from(row[si]) * alpha;
        }
        if dy != prev_dy {
            flush(&sum, prev_dy, &mut out);
            for (s, b) in sum.iter_mut().zip(&buf) {
                *s = beta * b;
            }
            prev_dy = dy;
        } else {
            for (s, b) in sum.iter_mut().zip(&buf) {
                *s += beta * b;
            }
        }
    }
    flush(&sum, prev_dy, &mut out);
    Ok(out)
}

// ---- remap, INTER_LINEAR on float32 ----

/// `cv2.remap(src, map_x, map_y, INTER_LINEAR)` on a float32 plane with float maps and the default constant border 0: the maps are
/// quantised to 1/32 pixel, the weights come from OpenCV's float table.
pub fn remap_linear_f32(
    src: &Img<f32>,
    map_x: &[f32],
    map_y: &[f32],
    w: usize,
    h: usize,
) -> Img<f32> {
    let tab1: Vec<[f32; 2]> = (0..32)
        .map(|i| {
            let x = i as f32 * (1f32 / 32f32);
            [1f32 - x, x]
        })
        .collect();
    let mut out = Img::new(w, h);
    let (sw, sh) = (src.w as i64, src.h as i64);
    for i in 0..w * h {
        let sx = (map_x[i] * 32f32).round_ties_even() as i32;
        let sy = (map_y[i] * 32f32).round_ties_even() as i32;
        let (fx, fy) = ((sx & 31) as usize, (sy & 31) as usize);
        let (x0, y0) = (i64::from((sx >> 5) as i16), i64::from((sy >> 5) as i16));
        if x0 >= sw || x0 + 1 < 0 || y0 >= sh || y0 + 1 < 0 {
            continue;
        }
        let px = |x: i64, y: i64| {
            if x >= 0 && y >= 0 && x < sw && y < sh {
                src.d[(y * sw + x) as usize]
            } else {
                0.0
            }
        };
        let wt = [
            tab1[fy][0] * tab1[fx][0],
            tab1[fy][0] * tab1[fx][1],
            tab1[fy][1] * tab1[fx][0],
            tab1[fy][1] * tab1[fx][1],
        ];
        out.d[i] = px(x0, y0) * wt[0]
            + px(x0 + 1, y0) * wt[1]
            + px(x0, y0 + 1) * wt[2]
            + px(x0 + 1, y0 + 1) * wt[3];
    }
    out
}

// ---- uint8 bilinear: warpAffine and remap, INTER_LINEAR, BORDER_REPLICATE ----

/// OpenCV's 8-bit bilinear step for one sample: `fx`, `fy` are the 5-bit fractions of the position. The weight table is
/// `(32 - fx) * (32 - fy) * 32` and its three kin (OpenCV corrects the one-off at fx = fy = 0 back to a sum of 32768), and the sum is
/// rounded back with `(v + 2^14) >> 15`.
fn bilinear_u8(s: [[u8; 2]; 2], fx: i32, fy: i32) -> u8 {
    let (gx, gy) = (32 - fx, 32 - fy);
    let v = (i32::from(s[0][0]) * gx * gy
        + i32::from(s[0][1]) * fx * gy
        + i32::from(s[1][0]) * gx * fy
        + i32::from(s[1][1]) * fx * fy)
        * 32;
    ((v + (1 << 14)) >> 15) as u8
}

/// The four neighbours of `(x0, y0)` with the border replicated.
fn replicate4(src: &Plane, x0: i32, y0: i32) -> [[u8; 2]; 2] {
    let at = |x: i32, y: i32| {
        let x = x.clamp(0, src.w as i32 - 1) as usize;
        let y = y.clamp(0, src.h as i32 - 1) as usize;
        src.d[y * src.w + x]
    };
    [
        [at(x0, y0), at(x0 + 1, y0)],
        [at(x0, y0 + 1), at(x0 + 1, y0 + 1)],
    ]
}

/// `cv2.warpAffine(src, m, (w, h), flags=INTER_LINEAR, borderMode=BORDER_REPLICATE)` on a uint8 plane (forward matrix): the fixed-point `AB`
/// form with 10 bits, positions kept to 1/32 pixel.
pub fn warp_affine_linear_replicate(src: &Plane, m: &[[f64; 3]; 2], w: usize, h: usize) -> Plane {
    const AB_BITS: i32 = 10;
    const INTER_BITS: i32 = 5;
    const AB_SCALE: f64 = (1 << AB_BITS) as f64;
    let im = invert_affine(m);
    let round_delta = (1 << AB_BITS) / (1 << INTER_BITS) / 2;
    let adelta: Vec<i32> = (0..w)
        .map(|x| sat_i32(im[0][0] * x as f64 * AB_SCALE))
        .collect();
    let bdelta: Vec<i32> = (0..w)
        .map(|x| sat_i32(im[1][0] * x as f64 * AB_SCALE))
        .collect();
    let mut out = Img::new(w, h);
    if src.w == 0 || src.h == 0 {
        return out;
    }
    for y in 0..h {
        let x0 = sat_i32((im[0][1] * y as f64 + im[0][2]) * AB_SCALE).wrapping_add(round_delta);
        let y0 = sat_i32((im[1][1] * y as f64 + im[1][2]) * AB_SCALE).wrapping_add(round_delta);
        for x in 0..w {
            let sx = x0.wrapping_add(adelta[x]) >> (AB_BITS - INTER_BITS);
            let sy = y0.wrapping_add(bdelta[x]) >> (AB_BITS - INTER_BITS);
            let (ix, iy) = (
                i32::from((sx >> INTER_BITS).clamp(-32768, 32767) as i16),
                i32::from((sy >> INTER_BITS).clamp(-32768, 32767) as i16),
            );
            out.d[y * w + x] = bilinear_u8(replicate4(src, ix, iy), sx & 31, sy & 31);
        }
    }
    out
}

/// `cv2.remap(src, map_x, map_y, INTER_LINEAR, borderMode=BORDER_REPLICATE)` on one uint8 channel with float maps (`w` x `h`, row-major).
pub fn remap_linear_replicate_u8(
    src: &Plane,
    map_x: &[f32],
    map_y: &[f32],
    w: usize,
    h: usize,
) -> Plane {
    let mut out = Img::new(w, h);
    if src.w == 0 || src.h == 0 {
        return out;
    }
    for i in 0..w * h {
        let sx = (map_x[i] * 32f32).round_ties_even() as i32;
        let sy = (map_y[i] * 32f32).round_ties_even() as i32;
        let (ix, iy) = (
            i32::from((sx >> 5).clamp(-32768, 32767) as i16),
            i32::from((sy >> 5).clamp(-32768, 32767) as i16),
        );
        out.d[i] = bilinear_u8(replicate4(src, ix, iy), sx & 31, sy & 31);
    }
    out
}

/// `cv2.pointPolygonTest(contour, pt, True)` for a float32 contour: the signed distance of `pt` to the polygon (positive inside).
/// The differences are taken in float32 and widened, as the C++ does with `Point2f`.
pub fn point_polygon_test(poly: &[[f32; 2]], pt: [f32; 2]) -> f64 {
    let Some(&last) = poly.last() else {
        return f64::NEG_INFINITY;
    };
    let mut v = last;
    let (mut min_num, mut min_den, mut counter) = (f64::from(f32::MAX), 1.0f64, 0u32);
    for &cur in poly {
        let v0 = v;
        v = cur;
        let (dx, dy) = (f64::from(v[0] - v0[0]), f64::from(v[1] - v0[1]));
        let (dx1, dy1) = (f64::from(pt[0] - v0[0]), f64::from(pt[1] - v0[1]));
        let (dx2, dy2) = (f64::from(pt[0] - v[0]), f64::from(pt[1] - v[1]));
        let (num, den) = if dx1 * dx + dy1 * dy <= 0.0 {
            (dx1 * dx1 + dy1 * dy1, 1.0)
        } else if dx2 * dx + dy2 * dy >= 0.0 {
            (dx2 * dx2 + dy2 * dy2, 1.0)
        } else {
            let n = dy1 * dx - dx1 * dy;
            (n * n, dx * dx + dy * dy)
        };
        if min_num * den > min_den * num {
            min_num = num;
            min_den = den;
            if min_num == 0.0 {
                break;
            }
        }
        if (v0[1] <= pt[1] && v[1] <= pt[1])
            || (v0[1] > pt[1] && v[1] > pt[1])
            || (v0[0] < pt[0] && v[0] < pt[0])
        {
            continue;
        }
        let mut c = dy1 * dx - dx1 * dy;
        if dy < 0.0 {
            c = -c;
        }
        counter += u32::from(c > 0.0);
    }
    let r = (min_num / min_den).sqrt();
    if counter % 2 == 0 { -r } else { r }
}
