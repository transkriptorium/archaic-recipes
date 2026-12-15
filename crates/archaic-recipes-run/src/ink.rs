//! Ink-snapped word edges in frame space. A line is straightened along PERO's per-frame baseline points (`fx`/`fy` of the v2 matrix,
//! `docs/PERO_V2.md`): column `c` of the straightened crop is frame position `c / SUB` (frame `t`'s centre `t + 0.5` is column `SUB * t + 2`, the crop column the
//! service maps to `fx[t]`), its rows run along the baseline normal. Word spans
//! from the alignment (`align::spans`, in frames) then move to the ink: the left edge to the first ink column, the right edge to the last one, each
//! within the span widened by half a mean character and never past the midpoint of the gap to a neighbouring word.
use image::GrayImage;

/// Straightened columns per frame (the network's width stride is 4 input pixels).
pub const SUB: usize = 4;

/// How a straightened line is binarised.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Binarize {
    /// Sauvola: ink where `v < m * (1 + k * (s / 128 - 1))` over a square `window` (`0`: the crop's height, about one line height).
    Sauvola { window: u32, k: f64 },
    /// Otsu's global threshold, for comparison.
    Otsu,
}

impl Default for Binarize {
    fn default() -> Self {
        Binarize::Sauvola { window: 0, k: 0.2 }
    }
}

/// The page point of frame position `f` on the baseline (frame `t`'s centre is `f = t + 0.5`), linear between frame centres and extrapolated
/// past the ends.
pub fn point_at(fx: &[i32], fy: &[i32], f: f64) -> (f64, f64) {
    let n = fx.len();
    if n < 2 {
        // one frame: the network stride, 4 pixels per frame, along x
        return (f64::from(fx[0]) + (f - 0.5) * 4.0, f64::from(fy[0]));
    }
    let u = f - 0.5;
    let t = (u.floor().max(0.0) as usize).min(n - 2);
    let a = u - t as f64;
    let p = |v: &[i32]| f64::from(v[t]) + a * f64::from(v[t + 1] - v[t]);
    (p(fx), p(fy))
}

/// The unit normal of the baseline at frame position `f`, pointing up the line (towards the ascenders), from the frames two either side.
pub fn normal_at(fx: &[i32], fy: &[i32], f: f64) -> (f64, f64) {
    let n = fx.len();
    let t = ((f - 0.5).round().max(0.0) as usize).min(n - 1);
    let (a, b) = (t.saturating_sub(2), (t + 2).min(n - 1));
    let (dx, dy) = (f64::from(fx[b] - fx[a]), f64::from(fy[b] - fy[a]));
    let len = dx.hypot(dy);
    if len == 0.0 {
        return (0.0, -1.0);
    }
    (dy / len, -dx / len)
}

/// A straightened line: `SUB` columns per frame, the baseline at row `top`; `inside` marks the pixels within the line's band.
pub struct Strip {
    pub img: GrayImage,
    pub inside: Vec<bool>,
    pub top: u32,
}

/// The line straightened along its baseline, each frame's column kept from `band[t].0` above the baseline to `band[t].1` below it (along the
/// normal: the line polygon's extent at that frame), nearest pixel; outside the band or the page is white and not `inside`.
pub fn straighten(page: &GrayImage, fx: &[i32], fy: &[i32], band: &[(f64, f64)]) -> Strip {
    let top = band.iter().map(|b| b.0).fold(0.0, f64::max).ceil();
    let bottom = band.iter().map(|b| b.1).fold(0.0, f64::max).ceil();
    let (w, h) = (fx.len() * SUB, (top + bottom) as u32);
    let mut inside = vec![false; w * h as usize];
    let img = GrayImage::from_fn(w as u32, h, |c, r| {
        let f = f64::from(c) / SUB as f64;
        let (up, down) = band[(c as usize / SUB).min(band.len() - 1)];
        let o = top - f64::from(r) - 0.5;
        let ((x, y), (nx, ny)) = (point_at(fx, fy, f), normal_at(fx, fy, f));
        let (px, py) = ((x + o * nx).round(), (y + o * ny).round());
        if o > up
            || -o > down
            || px < 0.0
            || py < 0.0
            || px >= f64::from(page.width())
            || py >= f64::from(page.height())
        {
            return image::Luma([255]);
        }
        inside[r as usize * w + c as usize] = true;
        *page.get_pixel(px as u32, py as u32)
    });
    Strip {
        img,
        inside,
        top: top as u32,
    }
}

/// The ink mask (row-major, `true` = ink). A crop that comes out mostly ink is light text on a dark ground and is flipped.
pub fn binarize(g: &GrayImage, how: Binarize) -> Vec<bool> {
    let (w, h) = (g.width() as usize, g.height() as usize);
    let px = g.as_raw();
    let mut ink: Vec<bool> = match how {
        Binarize::Otsu => {
            let mut hist = [0u64; 256];
            px.iter().for_each(|&v| hist[v as usize] += 1);
            let total = px.len() as f64;
            let sum: f64 = (0..256).map(|i| i as f64 * hist[i] as f64).sum();
            let (mut wb, mut sb, mut best, mut thr) = (0.0, 0.0, -1.0, 0u8);
            for (i, &c) in hist.iter().enumerate() {
                wb += c as f64;
                sb += i as f64 * c as f64;
                let wf = total - wb;
                if wb == 0.0 || wf == 0.0 {
                    continue;
                }
                let d = sb / wb - (sum - sb) / wf;
                if wb * wf * d * d > best {
                    (best, thr) = (wb * wf * d * d, i as u8);
                }
            }
            px.iter().map(|&v| v <= thr).collect()
        }
        Binarize::Sauvola { window, k } => {
            let r = (if window == 0 { h } else { window as usize }) / 2;
            // integral images of v and v^2, one row and column of zeros in front
            let (iw, mut s1, mut s2) = (
                w + 1,
                vec![0f64; (w + 1) * (h + 1)],
                vec![0f64; (w + 1) * (h + 1)],
            );
            for y in 0..h {
                let (mut a, mut b) = (0.0, 0.0);
                for x in 0..w {
                    let v = f64::from(px[y * w + x]);
                    a += v;
                    b += v * v;
                    s1[(y + 1) * iw + x + 1] = s1[y * iw + x + 1] + a;
                    s2[(y + 1) * iw + x + 1] = s2[y * iw + x + 1] + b;
                }
            }
            (0..w * h)
                .map(|i| {
                    let (x, y) = (i % w, i / w);
                    let (x0, x1, y0, y1) = (
                        x.saturating_sub(r),
                        (x + r + 1).min(w),
                        y.saturating_sub(r),
                        (y + r + 1).min(h),
                    );
                    let area = ((x1 - x0) * (y1 - y0)) as f64;
                    let box_sum = |s: &[f64]| {
                        s[y1 * iw + x1] - s[y0 * iw + x1] - s[y1 * iw + x0] + s[y0 * iw + x0]
                    };
                    let m = box_sum(&s1) / area;
                    let sd = (box_sum(&s2) / area - m * m).max(0.0).sqrt();
                    f64::from(px[i]) < m * (1.0 + k * (sd / 128.0 - 1.0))
                })
                .collect()
        }
    };
    if ink.iter().filter(|&&b| b).count() * 2 > ink.len() {
        ink.iter_mut().for_each(|b| *b = !*b);
    }
    ink
}

/// Which ink components count when snapping.
#[derive(Clone, Copy, Debug)]
pub struct Keep {
    /// Smaller components are speckles.
    pub min_area: usize,
    /// Wider ones are rules or underlines.
    pub max_width: usize,
    /// Rows `[core.0, core.1)` around the baseline (the x-height zone).
    pub core: (usize, usize),
}

/// An 8-connected ink component: its columns `[lo, hi]`, whether it touches the band's edge (or the crop's), whether it reaches the core rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Comp {
    pub lo: usize,
    pub hi: usize,
    pub edge: bool,
    pub core: bool,
}

/// The ink components inside the band (`Strip::inside`), speckles and rules already left out.
pub fn components(mask: &[bool], inside: &[bool], w: usize, keep: Keep) -> Vec<Comp> {
    let h = mask.len().checked_div(w).unwrap_or(0);
    let (mut seen, mut out, mut stack) = (vec![false; mask.len()], vec![], vec![]);
    for start in 0..mask.len() {
        if !mask[start] || !inside[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let (mut area, mut lo, mut hi, mut edge, mut core) = (0, w, 0, false, false);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            (area, lo, hi) = (area + 1, lo.min(x), hi.max(x));
            core |= (keep.core.0..keep.core.1).contains(&y);
            edge |= y == 0 || y + 1 == h;
            for ny in y.saturating_sub(1)..(y + 2).min(h) {
                for nx in x.saturating_sub(1)..(x + 2).min(w) {
                    let j = ny * w + nx;
                    edge |= !inside[j];
                    if mask[j] && inside[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        if area >= keep.min_area && hi - lo < keep.max_width {
            out.push(Comp { lo, hi, edge, core });
        }
    }
    out
}

/// Word spans `[x0, x1)` in columns (in order, not overlapping) moved to the ink: the left edge to the first ink column, the right edge past the
/// last. Each edge moves at most `half` either way (growing or trimming) and never past the midpoint of the gap to a neighbour; an edge with no
/// ink in its reach stays. For a word, a component is ink when it lies mostly inside the span; one mostly outside counts only if it does not
/// touch the band's edge or reaches the core rows (so a neighbour line's descender beside the word stays out, an accented capital in it stays in).
pub fn snap(spans: &[(f64, f64)], comps: &[Comp], w: usize, half: f64) -> Vec<(f64, f64)> {
    (0..spans.len())
        .map(|i| {
            let (x0, x1) = spans[i];
            let mut ink = vec![false; w];
            for c in comps {
                let overlap = (c.hi as f64 + 1.0).min(x1) - (c.lo as f64).max(x0);
                if 2.0 * overlap >= (c.hi - c.lo + 1) as f64 || c.core || !c.edge {
                    ink[c.lo..=c.hi].iter_mut().for_each(|b| *b = true);
                }
            }
            let prev = i.checked_sub(1).map_or(0.0, |j| (spans[j].1 + x0) / 2.0);
            let next = spans.get(i + 1).map_or(w as f64, |s| (x1 + s.0) / 2.0);
            let cl = |v: f64| v.clamp(0.0, w as f64);
            let (l_lo, l_hi) = (
                cl((x0 - half).max(prev)).ceil() as usize,
                cl((x0 + half).min(x1)) as usize,
            );
            let (r_lo, r_hi) = (
                cl((x1 - half).max(x0)) as usize,
                cl((x1 + half).min(next)).floor() as usize,
            );
            let left = (l_lo..l_hi).find(|&c| ink[c]).map_or(x0, |c| c as f64);
            let right = (r_lo..r_hi)
                .rev()
                .find(|&c| ink[c])
                .map_or(x1, |c| (c + 1) as f64);
            if left < right {
                (left, right)
            } else {
                (x0, x1)
            }
        })
        .collect()
}

/// `snap` on one line of the page: word spans in frames in, ink-snapped spans in frames out. `band[t]` is how far the line reaches above and
/// below the baseline at frame `t` (along the normal), `half_char` half a mean character in frames.
pub fn snap_line(
    page: &GrayImage,
    fx: &[i32],
    fy: &[i32],
    band: &[(f64, f64)],
    words: &[(f64, f64)],
    half_char: f64,
    how: Binarize,
) -> Vec<(f64, f64)> {
    if fx.is_empty() || fx.len() != fy.len() || band.len() != fx.len() {
        return words.to_vec();
    }
    let st = straighten(page, fx, fy, band);
    if st.img.height() == 0 {
        return words.to_vec();
    }
    let mut ups: Vec<f64> = band.iter().map(|b| b.0).collect();
    ups.sort_by(f64::total_cmp);
    let (up, h) = (ups[ups.len() / 2], f64::from(st.img.height()));
    let top = st.top as usize;
    let s = SUB as f64;
    let keep = Keep {
        min_area: ((0.04 * h).powi(2).round() as usize).max(3),
        max_width: (6.0 * half_char * s).ceil() as usize,
        // the x-height zone: about a third of the ascender height above the baseline
        core: (top.saturating_sub((0.35 * up).ceil() as usize), top + 1),
    };
    let w = st.img.width() as usize;
    let comps = components(&binarize(&st.img, how), &st.inside, w, keep);
    let in_cols: Vec<_> = words.iter().map(|&(a, b)| (a * s, b * s)).collect();
    snap(&in_cols, &comps, w, half_char * s)
        .into_iter()
        .map(|(a, b)| (a / s, b / s))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Components over columns `[a, b)` that reach the core rows.
    fn comps(ranges: &[(usize, usize)]) -> Vec<Comp> {
        ranges
            .iter()
            .map(|&(lo, b)| Comp {
                lo,
                hi: b - 1,
                edge: false,
                core: true,
            })
            .collect()
    }

    #[test]
    fn a_right_edge_mid_glyph_moves_to_the_ink_end() {
        // the last letter's ink runs to 30; the alignment stopped at 22, mid-glyph
        let ink = comps(&[(10, 14), (16, 30)]);
        assert_eq!(snap(&[(12.0, 22.0)], &ink, 60, 10.0), [(10.0, 30.0)]);
        // half a character is the most it may move
        assert_eq!(snap(&[(12.0, 22.0)], &ink, 60, 4.0), [(10.0, 26.0)]);
    }

    #[test]
    fn trimming_is_bounded_like_growth() {
        // only the last letter's ink survived: the left edge may not jump to it
        let ink = comps(&[(36, 40)]);
        assert_eq!(snap(&[(10.0, 40.0)], &ink, 60, 4.0), [(10.0, 40.0)]);
        assert_eq!(
            snap(&[(12.0, 40.0)], &comps(&[(9, 40)]), 60, 4.0),
            [(9.0, 40.0)]
        );
    }

    #[test]
    fn a_component_touching_the_band_edge_counts_inside_the_word_only() {
        let c = |lo, hi| Comp {
            lo,
            hi,
            edge: true,
            core: false,
        };
        // an accented capital inside the word, a descender of the line above just after it
        let ink = [c(10, 19), c(20, 29), c(31, 36)];
        assert_eq!(snap(&[(10.0, 28.0)], &ink, 60, 8.0), [(10.0, 30.0)]);
    }

    #[test]
    fn touching_words_meet_at_the_gap_midpoint() {
        let ink = comps(&[(10, 50)]);
        let s = snap(&[(10.0, 28.0), (32.0, 50.0)], &ink, 60, 8.0);
        assert_eq!(s, [(10.0, 30.0), (30.0, 50.0)]);
    }

    #[test]
    fn speckles_below_the_floor_are_not_ink() {
        let (w, h) = (60, 10);
        let mut m = vec![false; w * h];
        for y in 2..8 {
            for x in 10..20 {
                m[y * w + x] = true;
            }
        }
        m[5 * w + 30] = true; // a one-pixel speckle after the word
        let keep = Keep {
            min_area: 3,
            max_width: 60,
            core: (0, h),
        };
        let c = components(&m, &vec![true; w * h], w, keep);
        assert_eq!(c, comps(&[(10, 20)]));
        assert_eq!(snap(&[(10.0, 16.0)], &c, w, 20.0), [(10.0, 20.0)]);
    }

    /// A white page, frame `t`'s centre at x 4t + 2 on a baseline `base(x)`; `ink(x, y)` paints black.
    fn line(
        base: impl Fn(f64) -> f64,
        ink: impl Fn(u32, u32) -> bool,
    ) -> (GrayImage, Vec<i32>, Vec<i32>) {
        let page = GrayImage::from_fn(200, 120, |x, y| {
            image::Luma([if ink(x, y) { 0 } else { 255 }])
        });
        let fx: Vec<i32> = (0..50).map(|t| 4 * t + 2).collect();
        let fy = fx
            .iter()
            .map(|&x| base(f64::from(x)).round() as i32)
            .collect();
        (page, fx, fy)
    }

    const BAND: [(f64, f64); 50] = [(30.0, 10.0); 50];

    #[test]
    fn a_line_is_snapped_in_frame_space() {
        // a word printed at x 40..80 over the baseline y 50
        let (page, fx, fy) = line(
            |_| 50.0,
            |x, y| (40..80).contains(&x) && (30..50).contains(&y),
        );
        for how in [Binarize::default(), Binarize::Otsu] {
            let s = snap_line(&page, &fx, &fy, &BAND, &[(10.5, 18.0)], 3.0, how);
            assert_eq!(s, [(10.0, 20.0)], "{how:?}");
        }
    }

    #[test]
    fn a_descender_of_the_line_above_does_not_move_the_edge() {
        // a tail from the line above enters the band (it starts 20 px above the baseline) right after the word
        let (page, fx, fy) = line(
            |_| 50.0,
            |x, y| {
                ((40..80).contains(&x) && (30..50).contains(&y))
                    || ((80..90).contains(&x) && (5..26).contains(&y))
            },
        );
        let s = snap_line(
            &page,
            &fx,
            &fy,
            &BAND,
            &[(10.5, 18.0)],
            3.0,
            Binarize::default(),
        );
        assert_eq!(s, [(10.0, 20.0)]);
    }

    #[test]
    fn capitals_that_touch_the_band_top_keep_the_word_whole() {
        // the capitals reach above the band (top row y 20) and stop short of the x-height zone, as a band set too low leaves them
        let (page, fx, fy) = line(
            |_| 50.0,
            |x, y| (40..80).contains(&x) && (15..38).contains(&y),
        );
        let s = snap_line(
            &page,
            &fx,
            &fy,
            &BAND,
            &[(10.5, 18.0)],
            3.0,
            Binarize::default(),
        );
        assert_eq!(s, [(10.0, 20.0)]);
    }

    #[test]
    fn capitals_in_parentheses_keep_both_parentheses() {
        // `(LXXI)`: tall parentheses through the whole band, capitals touching its top only
        let (page, fx, fy) = line(
            |_| 50.0,
            |x, y| {
                ((38..40).contains(&x) || (82..84).contains(&x)) && (20..60).contains(&y)
                    || (42..80).contains(&x) && (15..38).contains(&y)
            },
        );
        let s = snap_line(
            &page,
            &fx,
            &fy,
            &BAND,
            &[(10.5, 20.5)],
            3.0,
            Binarize::default(),
        );
        assert_eq!(s, [(9.5, 21.0)]);
    }

    #[test]
    fn an_underline_is_not_ink() {
        let (page, fx, fy) = line(
            |_| 50.0,
            |x, y| {
                ((40..80).contains(&x) && (30..50).contains(&y))
                    || ((20..120).contains(&x) && (52..55).contains(&y))
            },
        );
        let s = snap_line(
            &page,
            &fx,
            &fy,
            &BAND,
            &[(10.5, 18.0)],
            3.0,
            Binarize::default(),
        );
        assert_eq!(s, [(10.0, 20.0)]);
    }

    #[test]
    fn a_slanted_line_is_snapped_along_its_baseline() {
        // the baseline runs down 1 px every 8; the word is printed rotated with it (its edges lie along the normal)
        let base = |x: f64| 40.0 + x / 8.0;
        let (page, fx, fy) = line(base, |x, y| {
            let (px, py, l) = (f64::from(x) + 0.5, f64::from(y) + 0.5 - 40.0, 65f64.sqrt());
            let along = (8.0 * px + py) / l * 8.0 / l; // the baseline x whose normal passes through the pixel
            let up = (px - 8.0 * py) / l;
            (40.0..80.0).contains(&along) && up > 0.0 && up < 20.0
        });
        let s = snap_line(
            &page,
            &fx,
            &fy,
            &BAND,
            &[(10.5, 18.0)],
            3.0,
            Binarize::default(),
        );
        assert!(
            (s[0].0 - 10.0).abs() <= 0.25 && (s[0].1 - 20.0).abs() <= 0.25,
            "{s:?}"
        );
    }

    #[test]
    fn light_text_on_a_dark_ground_is_flipped() {
        let g = GrayImage::from_fn(20, 10, |x, _| image::Luma([if x == 5 { 250 } else { 10 }]));
        let ink = binarize(&g, Binarize::Otsu);
        assert!(ink[5] && !ink[6]);
    }
}
