//! The pil primitives against Pillow's output (fixtures/bne/oracle/pil_vectors.json, from oracle/pilvec.py).
use archaic_recipes_transforms::pil::{self, Filter};
use image::{GrayImage, RgbImage};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn vectors() -> Value {
    let p = archaic_recipes_testkit::bne().join("oracle/pil_vectors.json");
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

fn bytes(v: &Value) -> Vec<u8> {
    match v.as_str() {
        Some(s) => (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect(),
        None => v
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_u64().unwrap() as u8)
            .collect(),
    }
}

fn rgb(v: &Value, k: &str) -> RgbImage {
    RgbImage::from_raw(
        v["w"].as_u64().unwrap() as u32,
        v["h"].as_u64().unwrap() as u32,
        bytes(&v[k]),
    )
    .unwrap()
}

fn same(got: &[u8], want: &Value, what: &str) {
    let hash: String = Sha256::digest(got)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        hash,
        want["sha256"].as_str().unwrap(),
        "{what}: first bytes {:?} vs {:?}",
        &got[..got.len().min(64)],
        want["head"]
    );
}

/// Pillow's image result: `null` means Pillow raised and we must refuse too.
fn same_img(got: Option<RgbImage>, want: &Value, what: &str) {
    match (got, want.is_null()) {
        (None, true) => {}
        (Some(g), false) => {
            assert_eq!(
                [u64::from(g.width()), u64::from(g.height())],
                [
                    want["size"][0].as_u64().unwrap(),
                    want["size"][1].as_u64().unwrap()
                ],
                "{what}: size"
            );
            same(g.as_raw(), want, what);
        }
        (g, _) => panic!(
            "{what}: ours is_some={} but Pillow raised={}",
            g.is_some(),
            want.is_null()
        ),
    }
}

fn each(k: &str) -> Vec<Value> {
    vectors()[k].as_array().unwrap().clone()
}

#[test]
fn crop_matches_pil() {
    for v in each("crop") {
        let b: Vec<i64> = v["box"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap())
            .collect();
        same_img(
            pil::crop_clamped(&rgb(&v, "rgb"), b[0], b[1], b[2], b[3]),
            &v["out"],
            &format!("crop {b:?}"),
        );
    }
}

#[test]
fn polygon_mask_matches_pil() {
    for v in each("polygon") {
        let pts: Vec<(f64, f64)> = v["pts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p[0].as_f64().unwrap(), p[1].as_f64().unwrap()))
            .collect();
        let m = pil::polygon_mask(
            v["w"].as_u64().unwrap() as u32,
            v["h"].as_u64().unwrap() as u32,
            &pts,
        );
        same(m.as_raw(), &v["out"], v["name"].as_str().unwrap());
    }
}

#[test]
fn composite_matches_pil() {
    for v in each("composite") {
        let (a, b) = (rgb(&v, "a"), rgb(&v, "b"));
        let m = GrayImage::from_raw(a.width(), a.height(), bytes(&v["mask"])).unwrap();
        same(pil::composite(&a, &b, &m).as_raw(), &v["out"], "composite");
    }
}

#[test]
fn percentile_truncates_like_int() {
    for v in each("percentile") {
        let got = pil::percentile_per_channel(&rgb(&v, "rgb"), v["q"].as_f64().unwrap());
        let want = (!v["out"].is_null()).then(|| <[u8; 3]>::try_from(bytes(&v["out"])).unwrap());
        assert_eq!(got, want, "q {} on {}x{}", v["q"], v["w"], v["h"]);
    }
}

#[test]
fn to_gray_matches_pil() {
    for v in each("gray") {
        same(pil::to_gray(&rgb(&v, "rgb")).as_raw(), &v["out"], "gray");
    }
}

#[test]
fn rectangle_width_matches_pil() {
    for v in each("rectangle") {
        let mut im = rgb(&v, "rgb");
        let b: Vec<i64> = v["box"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap())
            .collect();
        let c = bytes(&v["color"]);
        pil::rectangle_outline(
            &mut im,
            [b[0], b[1], b[2], b[3]],
            [c[0], c[1], c[2]],
            v["width"].as_u64().unwrap() as u32,
        );
        same(im.as_raw(), &v["out"], &format!("width {}", v["width"]));
    }
}

fn resize_case(name: &str, f: Filter) {
    let all: Vec<Value> = each("resize")
        .into_iter()
        .filter(|v| v["filter"] == name)
        .collect();
    assert!(!all.is_empty());
    for v in all {
        let (nw, nh) = (
            v["nw"].as_u64().unwrap() as u32,
            v["nh"].as_u64().unwrap() as u32,
        );
        same_img(
            pil::resize(&rgb(&v, "rgb"), nw, nh, f),
            &v["out"],
            &format!("{name} {}x{} -> {nw}x{nh}", v["w"], v["h"]),
        );
    }
}

#[test]
fn resize_bicubic_matches_pil() {
    resize_case("bicubic", Filter::Bicubic);
}

#[test]
fn resize_lanczos_matches_pil() {
    resize_case("lanczos", Filter::Lanczos);
}
