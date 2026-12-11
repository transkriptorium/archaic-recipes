//! Pillow-compatible image primitives (Pillow 12.3.0, the version `services/uv.lock` pins), so ports of the Python passes match PIL bit for bit.
//! Each function names the Pillow function it mirrors.
mod resample;

pub use resample::{Filter, resize};

use image::{GrayImage, Rgb, RgbImage};

/// `Image.crop((x0, y0, x1, y1))`: black where the box overhangs the image, a 0-size image for a zero-sized box,
/// `None` where Pillow raises (right < left or lower < upper). Callers clamp as the Python does.
pub fn crop_clamped(im: &RgbImage, x0: i64, y0: i64, x1: i64, y1: i64) -> Option<RgbImage> {
    if x1 < x0 || y1 < y0 {
        return None;
    }
    Some(RgbImage::from_fn(
        (x1 - x0) as u32,
        (y1 - y0) as u32,
        |x, y| {
            let (sx, sy) = (x0 + i64::from(x), y0 + i64::from(y));
            if sx < 0 || sy < 0 || sx >= i64::from(im.width()) || sy >= i64::from(im.height()) {
                Rgb([0, 0, 0])
            } else {
                *im.get_pixel(sx as u32, sy as u32)
            }
        },
    ))
}

/// `Image.convert('L')` of an RGB image: `L24` in Convert.c, (19595 R + 38470 G + 7471 B + 0x8000) >> 16.
pub fn to_gray(im: &RgbImage) -> GrayImage {
    GrayImage::from_fn(im.width(), im.height(), |x, y| {
        let p = im.get_pixel(x, y).0.map(u32::from);
        image::Luma([((p[0] * 19595 + p[1] * 38470 + p[2] * 7471 + 0x8000) >> 16) as u8])
    })
}

struct Edge {
    xmin: i32,
    xmax: i32,
    ymin: i32,
    ymax: i32,
    dx: f32,
    x0: i32,
    y0: i32,
}

fn add_edge(x0: i32, y0: i32, x1: i32, y1: i32) -> Edge {
    Edge {
        xmin: x0.min(x1),
        xmax: x0.max(x1),
        ymin: y0.min(y1),
        ymax: y0.max(y1),
        dx: if y0 == y1 {
            0.0
        } else {
            (x1 - x0) as f32 / (y1 - y0) as f32
        },
        x0,
        y0,
    }
}

// Draw.c ROUND_UP / ROUND_DOWN
fn round_up(f: f32) -> i32 {
    if f >= 0.0 {
        (f + 0.5).floor() as i32
    } else {
        -((f.abs() + 0.5).floor()) as i32
    }
}
fn round_down(f: f32) -> i32 {
    if f >= 0.0 {
        (f - 0.5).ceil() as i32
    } else {
        -((f.abs() - 0.5).ceil()) as i32
    }
}

fn hline(m: &mut GrayImage, x0: i32, y: i32, x1: i32) {
    let (w, h) = (m.width() as i32, m.height() as i32);
    if y < 0 || y >= h || x0 >= w || x1 < 0 {
        return;
    }
    for x in x0.max(0)..=x1.min(w - 1) {
        m.put_pixel(x as u32, y as u32, image::Luma([255]));
    }
}

/// `ImageDraw.polygon(pts, fill=255)` on an "L" image: `ImagingDrawPolygon` + `polygon_generic` (Draw.c). The corner joining is the one of
/// Pillow 11.2 and later; 11.1 draws some corners one pixel differently.
/// Vertices truncate to int as `_draw_polygon` does; 255 inside, edges included.
pub fn polygon_mask(w: u32, h: u32, pts: &[(f64, f64)]) -> GrayImage {
    let mut m = GrayImage::new(w, h);
    let xy: Vec<(i32, i32)> = pts.iter().map(|&(x, y)| (x as i32, y as i32)).collect();
    if xy.is_empty() {
        return m;
    }
    let mut e: Vec<Edge> = Vec::new();
    let c = xy.len();
    for i in 0..c - 1 {
        let ((x0, y0), (x1, y1)) = (xy[i], xy[i + 1]);
        if y0 == y1 && i != 0 && y0 == xy[i - 1].1 {
            // a horizontal line right after another one extends it
            if x1 > x0 && x0 > xy[i - 1].0 {
                e.last_mut().expect("edge").xmax = x1;
                continue;
            } else if x1 < x0 && x0 < xy[i - 1].0 {
                e.last_mut().expect("edge").xmin = x1;
                continue;
            }
        }
        e.push(add_edge(x0, y0, x1, y1));
    }
    if xy[c - 1] != xy[0] {
        e.push(add_edge(xy[c - 1].0, xy[c - 1].1, xy[0].0, xy[0].1));
    }
    let (mut ymin, mut ymax) = (h as i32 - 1, 0);
    let mut table: Vec<&Edge> = Vec::new();
    for ed in &e {
        ymin = ymin.min(ed.ymin);
        ymax = ymax.max(ed.ymax);
        if ed.ymin == ed.ymax {
            hline(&mut m, ed.xmin, ed.ymin, ed.xmax);
        } else {
            table.push(ed);
        }
    }
    ymin = ymin.max(0);
    ymax = ymax.min(h as i32);
    let at = |ed: &Edge, y: i32| (y - ed.y0) as f32 * ed.dx + ed.x0 as f32;
    let mut xx = vec![0f32; table.len() * 2 + 2];
    for y in ymin..=ymax {
        let mut j = 0;
        for (i, cur) in table.iter().enumerate() {
            if !(y >= cur.ymin && y <= cur.ymax) {
                continue;
            }
            xx[j] = at(cur, y);
            j += 1;
            if y == cur.ymax && y < ymax {
                xx[j] = xx[j - 1]; // needed to draw consistent polygons
                j += 1;
            } else if (y == cur.ymin || y == cur.ymax) && cur.dx != 0.0 {
                // connect discontiguous corners
                for other in table.iter().take(i).copied() {
                    if (y != other.ymin && y != other.ymax) || other.dx == 0.0 {
                        continue;
                    }
                    // do the two edges join to make a corner?
                    if xx[j - 1].round() == at(other, y).round() {
                        // the points of the edges on the next row, or on the previous one on the last row
                        let off = if y == cur.ymax { -1 } else { 1 };
                        let a = at(cur, y + off);
                        if y + off >= other.ymin && y + off <= other.ymax {
                            let b = at(other, y + off);
                            if xx[j - 1] > a + 1.0 && xx[j - 1] > b + 1.0 {
                                xx[j - 1] = a.max(b).round() + 1.0;
                            } else if xx[j - 1] < a - 1.0 && xx[j - 1] < b - 1.0 {
                                xx[j - 1] = a.min(b).round() - 1.0;
                            }
                            break;
                        }
                    }
                }
            }
        }
        xx[..j].sort_by(|a, b| a.partial_cmp(b).expect("finite"));
        for i in (1..j).step_by(2) {
            hline(&mut m, round_up(xx[i - 1]), y, round_down(xx[i]));
        }
    }
    m
}

/// `Image.composite(a, b, mask)`: `paste_mask_L` with `BLEND` = DIV255(b (255-m) + a m) (Paste.c, ImagingUtils.h).
pub fn composite(a: &RgbImage, b: &RgbImage, mask: &GrayImage) -> RgbImage {
    RgbImage::from_fn(a.width(), a.height(), |x, y| {
        let m = u32::from(mask.get_pixel(x, y)[0]);
        let (pa, pb) = (a.get_pixel(x, y), b.get_pixel(x, y));
        Rgb(std::array::from_fn(|c| {
            let t = u32::from(pb[c]) * (255 - m) + u32::from(pa[c]) * m + 128;
            (((t >> 8) + t) >> 8) as u8
        }))
    })
}

/// `tuple(int(v) for v in np.percentile(arr.reshape(-1, 3), q, axis=0))`: numpy 'linear' method, then truncation.
/// `None` for an empty image, where numpy has no percentile.
pub fn percentile_per_channel(im: &RgbImage, q: f64) -> Option<[u8; 3]> {
    if im.width() == 0 || im.height() == 0 {
        return None;
    }
    Some(std::array::from_fn(|c| {
        let mut v: Vec<u8> = im.pixels().map(|p| p[c]).collect();
        v.sort_unstable();
        let q = q / 100.0;
        let virt = (v.len() - 1) as f64 * q;
        let lo = virt.floor();
        let t = virt - lo;
        let (a, b) = (
            f64::from(v[lo as usize]),
            f64::from(v[(lo as usize + 1).min(v.len() - 1)]),
        );
        // numpy `_lerp`: a + (b-a) t, or b - (b-a)(1-t) from the midpoint up
        let r = if t >= 0.5 {
            b - (b - a) * (1.0 - t)
        } else {
            a + (b - a) * t
        };
        r as u8
    }))
}

/// `ImageDraw.rectangle(b, outline=rgb, width=width)`: `ImagingDrawRectangle` outline branch (Draw.c).
pub fn rectangle_outline(im: &mut RgbImage, b: [i64; 4], rgb: [u8; 3], width: u32) {
    let (x0, mut y0, x1, mut y1) = (b[0] as i32, b[1] as i32, b[2] as i32, b[3] as i32);
    if y0 > y1 {
        std::mem::swap(&mut y0, &mut y1);
    }
    let (w, h) = (im.width() as i32, im.height() as i32);
    let mut point = |x: i32, y: i32| {
        if x >= 0 && x < w && y >= 0 && y < h {
            im.put_pixel(x as u32, y as u32, Rgb(rgb));
        }
    };
    // `line` on a vertical run draws |ya - yb| points from ya, not including yb
    let vline = |x: i32, ya: i32, yb: i32, point: &mut dyn FnMut(i32, i32)| {
        let step = if yb < ya { -1 } else { 1 };
        for i in 0..(yb - ya).abs() {
            point(x, ya + i * step);
        }
    };
    let width = width.max(1) as i32;
    for i in 0..width {
        for y in [y0 + i, y1 - i] {
            for x in x0..=x1 {
                point(x, y);
            }
        }
        vline(x1 - i, y0 + width, y1 - width + 1, &mut point);
        vline(x0 + i, y0 + width, y1 - width + 1, &mut point);
    }
}
