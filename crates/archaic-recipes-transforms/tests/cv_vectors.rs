//! The tables::cv primitives against OpenCV 5.0.0.93 (fixtures/bne/oracle/cv_vectors.json, from oracle/cvvec.py).
use archaic_recipes_transforms::tables::cv::*;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn vectors() -> Value {
    let p = archaic_recipes_testkit::bne().join("oracle/cv_vectors.json");
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

fn unhex(v: &Value) -> Vec<u8> {
    let s = v.as_str().unwrap();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn f64_bits(v: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(v.as_str().unwrap(), 16).unwrap())
}

fn matrix(v: &Value) -> [[f64; 3]; 2] {
    let m: Vec<f64> = v.as_array().unwrap().iter().map(f64_bits).collect();
    [[m[0], m[1], m[2]], [m[3], m[4], m[5]]]
}

fn u(v: &Value, k: &str) -> usize {
    if k.is_empty() {
        v.as_u64().unwrap() as usize
    } else {
        v[k].as_u64().unwrap() as usize
    }
}

fn same(got: &[u8], want: &Value, what: &str) {
    let hash: String = Sha256::digest(got)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let diff = got
        .iter()
        .zip(want["head"].as_array().unwrap())
        .position(|(g, w)| u64::from(*g) != w.as_u64().unwrap());
    assert_eq!(
        hash,
        want["sha256"].as_str().unwrap(),
        "{what}: first differing head byte {diff:?}"
    );
}

fn plane(c: &Value) -> Plane {
    Plane::from_raw(u(c, "w"), u(c, "h"), unhex(&c["src"]))
}

#[test]
fn gaussian_kernel_matches_opencv() {
    for c in vectors()["gauss_kernel"].as_array().unwrap() {
        let n = u(c, "n");
        let want: Vec<f64> = c["k"].as_array().unwrap().iter().map(f64_bits).collect();
        let got = gaussian_kernel(n).unwrap();
        assert_eq!(
            got.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            want.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            "kernel {n}"
        );
        let kf = unhex(&c["kf"]);
        let want32: Vec<u32> = kf
            .chunks(4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        assert_eq!(
            gaussian_kernel_f32(n)
                .unwrap()
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>(),
            want32,
            "f32 kernel {n}"
        );
    }
}

#[test]
fn float_gaussian_blur_matches_opencv_bit_for_bit() {
    for c in vectors()["blur"].as_array().unwrap() {
        let raw = unhex(&c["src"]);
        let f: Vec<f32> = raw
            .chunks(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        let got = gaussian_blur_f32(&Img::from_raw(u(c, "w"), u(c, "h"), f), u(c, "n")).unwrap();
        let bytes: Vec<u8> = got.d.iter().flat_map(|v| v.to_le_bytes()).collect();
        same(
            &bytes,
            &c["out"],
            &format!("blur {}x{} n {}", c["w"], c["h"], c["n"]),
        );
    }
}

#[test]
fn adaptive_threshold_matches_opencv() {
    for c in vectors()["adaptive"].as_array().unwrap() {
        let (w, h, b) = (u(c, "w"), u(c, "h"), u(c, "block"));
        if b < 7 {
            continue;
        }
        let got = adaptive_threshold_gaussian_inv(&plane(c), b, c["c"].as_f64().unwrap()).unwrap();
        same(
            &got.d,
            &c["out"],
            &format!("adaptiveThreshold {w}x{h} block {b}"),
        );
    }
}

#[test]
fn morphology_and_dilate_match_opencv() {
    for c in vectors()["morph"].as_array().unwrap() {
        let (kw, kh) = (u(c, "kw"), u(c, "kh"));
        let p = plane(c);
        let tag = format!("{}x{} kernel {kh}x{kw}", p.w, p.h);
        same(
            &morph_open(&p, kw, kh).d,
            &c["open"],
            &format!("open {tag}"),
        );
        same(
            &morph_close(&p, kw, kh).d,
            &c["close"],
            &format!("close {tag}"),
        );
        same(
            &dilate(&p, kw, kh).d,
            &c["dilate"],
            &format!("dilate {tag}"),
        );
        same(&erode(&p, kw, kh).d, &c["erode"], &format!("erode {tag}"));
    }
}

#[test]
fn rotation_matrix_matches_opencv() {
    for c in vectors()["rotation"].as_array().unwrap() {
        let got = rotation_matrix_2d(
            (c["cx"].as_f64().unwrap(), c["cy"].as_f64().unwrap()),
            c["angle"].as_f64().unwrap(),
            1.0,
        );
        let want = matrix(&c["m"]);
        for (g, w) in got.iter().flatten().zip(want.iter().flatten()) {
            assert_eq!(g.to_bits(), w.to_bits(), "rotation {c}");
        }
    }
}

#[test]
fn warp_affine_nearest_matches_opencv() {
    for c in vectors()["warp"].as_array().unwrap() {
        let (w, h) = (u(c, "w"), u(c, "h"));
        let m = matrix(&c["m"]);
        let raw = unhex(&c["src"]);
        let got: Vec<u8> = if c["kind"] == "f32" {
            let f: Vec<f32> = raw
                .chunks(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                .collect();
            warp_affine_nearest(&Img::from_raw(w, h, f), &m, w, h)
                .d
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect()
        } else {
            warp_affine_nearest(&Plane::from_raw(w, h, raw), &m, w, h).d
        };
        same(
            &got,
            &c["out"],
            &format!("warp {w}x{h} angle {}", c["angle"]),
        );
    }
}

#[test]
fn resize_area_matches_opencv() {
    for c in vectors()["area"].as_array().unwrap() {
        let got = resize_area(&plane(c), u(c, "dw"), u(c, "dh")).unwrap();
        same(
            &got.d,
            &c["out"],
            &format!("area {}x{} -> {}x{}", c["w"], c["h"], c["dw"], c["dh"]),
        );
    }
}

#[test]
fn remap_linear_matches_opencv() {
    let f32s = |v: &Value| -> Vec<f32> {
        unhex(v)
            .chunks(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    };
    for c in vectors()["remap"].as_array().unwrap() {
        let (w, h) = (u(c, "w"), u(c, "h"));
        let got = remap_linear_f32(
            &Img::from_raw(w, h, f32s(&c["src"])),
            &f32s(&c["mx"]),
            &f32s(&c["my"]),
            w,
            h,
        );
        let bytes: Vec<u8> = got.d.iter().flat_map(|v| v.to_le_bytes()).collect();
        same(&bytes, &c["out"], &format!("remap {w}x{h}"));
    }
}

/// Real cuts of a fixture page: a table crop and a margin strip, with the block sizes and kernels the pass derives for them.
#[test]
fn real_page_cuts_match_opencv() {
    for c in vectors()["real"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let g = plane(c);
        let ink = adaptive_threshold_gaussian_inv(&g, u(c, "block"), 12.0).unwrap();
        same(&ink.d, &c["adaptive"], &format!("{name} adaptiveThreshold"));
        let ink = Plane::from_raw(
            ink.w,
            ink.h,
            ink.d.iter().map(|&v| u8::from(v > 0)).collect(),
        );
        for m in c["morph"].as_array().unwrap() {
            let (kw, kh) = (u(m, "kw"), u(m, "kh"));
            let tag = format!("{name} kernel {kh}x{kw}");
            same(
                &morph_open(&ink, kw, kh).d,
                &m["open"],
                &format!("open {tag}"),
            );
            same(
                &morph_close(&ink, kw, kh).d,
                &m["close"],
                &format!("close {tag}"),
            );
            same(
                &dilate(&ink, kw, kh).d,
                &m["dilate"],
                &format!("dilate {tag}"),
            );
            same(&erode(&ink, kw, kh).d, &m["erode"], &format!("erode {tag}"));
        }
    }
}

#[test]
fn unsupported_sizes_are_errors_not_panics() {
    let g = Plane::from_raw(20, 20, vec![0; 400]);
    for block in [5usize, 3, 1, 0, 16] {
        let e = adaptive_threshold_gaussian_inv(&g, block, 12.0)
            .unwrap_err()
            .to_string();
        assert!(e.contains("block size"), "block {block}: {e}");
    }
    assert!(gaussian_kernel(10).is_err());
    assert!(gaussian_blur_f32(&Img::from_raw(2, 2, vec![0f32; 4]), 5).is_err());
    assert!(resize_area(&g, 30, 10).is_err());
    assert!(resize_area(&g, 0, 10).is_err());
}

#[test]
fn uint8_bilinear_warp_and_remap_match_opencv() {
    for c in vectors()["warp_lin"].as_array().unwrap() {
        let (w, h) = (u(c, "w"), u(c, "h"));
        let got = warp_affine_linear_replicate(&plane(c), &matrix(&c["m"]), w, h);
        same(
            &got.d,
            &c["out"],
            &format!("warp_lin {w}x{h} angle {}", c["angle"]),
        );
    }
    let f32s = |v: &Value| -> Vec<f32> {
        unhex(v)
            .chunks(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    };
    for c in vectors()["remap_u8"].as_array().unwrap() {
        let (w, h) = (u(c, "w"), u(c, "h"));
        let (mx, my) = (f32s(&c["mx"]), f32s(&c["my"]));
        let raw = unhex(&c["src"]);
        let chans: Vec<Plane> = (0..3)
            .map(|k| {
                let p = Plane::from_raw(w, h, raw.chunks(3).map(|px| px[k]).collect());
                remap_linear_replicate_u8(&p, &mx, &my, w, h)
            })
            .collect();
        let got: Vec<u8> = (0..w * h)
            .flat_map(|i| (0..3).map(move |k| (k, i)))
            .map(|(k, i)| chans[k].d[i])
            .collect();
        same(&got, &c["out"], &format!("remap_u8 {w}x{h}"));
    }
}

#[test]
fn component_label_order_matches_opencv() {
    for c in vectors()["cc"].as_array().unwrap() {
        let got = archaic_recipes_transforms::tables::fit::components(&plane(c));
        let want: Vec<(usize, usize, usize, usize)> = c["boxes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| (u(&b[0], ""), u(&b[1], ""), u(&b[2], ""), u(&b[3], "")))
            .collect();
        assert_eq!(got, want, "{}x{}", c["w"], c["h"]);
    }
}

/// Exact ties (half and quarter pixel positions): OpenCV 5.0 rounds them to even, 4.x rounded them up.
#[test]
fn exact_ties_round_to_even_like_opencv_5() {
    let f32s = |v: &Value| -> Vec<f32> {
        unhex(v)
            .chunks(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    };
    for c in vectors()["ties"].as_array().unwrap() {
        let (w, h) = (u(c, "w"), u(c, "h"));
        let what = format!("{} {}", c["kind"], c["name"]);
        let got = match c["kind"].as_str().unwrap() {
            "remap" => {
                let ow = u(c, "ow");
                remap_linear_replicate_u8(&plane(c), &f32s(&c["mx"]), &f32s(&c["my"]), ow, 1).d
            }
            "warp_lin" => warp_affine_linear_replicate(&plane(c), &matrix(&c["m"]), w, h).d,
            _ => warp_affine_nearest(&plane(c), &matrix(&c["m"]), w, h).d,
        };
        same(&got, &c["out"], &what);
    }
}
