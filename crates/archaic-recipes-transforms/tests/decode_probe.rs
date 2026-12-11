//! Measurement, not parity: the `image` crate's JPEG decode (zune-jpeg) is not bit-exact with Pillow's
//! libjpeg-turbo, and we accept that. This pins the observed bounds so a decoder change that makes it worse is caught.
//! Measured on the 12 fixture pages (all 4:2:0): max abs 4 per RGB channel, 1 on luma, 1 on the 16x16 thumbnails.
//! Compares to fixtures/bne/oracle/decode.json (oracle/pilvec.py): the thumbnail and three 64x64 samples per page.
use archaic_recipes_transforms::pil;
use serde_json::Value;

fn pages() -> Value {
    let path = archaic_recipes_testkit::bne().join("oracle/decode.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn jpeg_decode_stays_within_measured_bounds_of_pillow() {
    for (pid, w) in pages().as_object().unwrap() {
        let im = archaic_recipes_testkit::image(pid).to_rgb8();
        assert_eq!(
            [u64::from(im.width()), u64::from(im.height())],
            [w["w"].as_u64().unwrap(), w["h"].as_u64().unwrap()],
            "{pid} size"
        );
        let (iw, ih) = (i64::from(im.width()), i64::from(im.height()));
        // the same three boxes as oracle/pilvec.py regions(): corner, centre, right edge
        let boxes = [(0, 0), (iw / 2 - 32, ih / 2 - 32), (iw - 64, ih / 2 - 32)];
        for ((x, y), hex) in boxes.into_iter().zip(w["samples"].as_array().unwrap()) {
            let hex = hex.as_str().unwrap();
            let theirs: Vec<u8> = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            let mine = pil::crop_clamped(&im, x, y, x + 64, y + 64).unwrap();
            let rgb_max = mine
                .as_raw()
                .iter()
                .zip(&theirs)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(
                rgb_max <= 4,
                "{pid} at {x},{y}: RGB differs from Pillow by {rgb_max}"
            );
            let theirs = image::RgbImage::from_raw(64, 64, theirs).unwrap();
            let luma_max = pil::to_gray(&mine)
                .as_raw()
                .iter()
                .zip(pil::to_gray(&theirs).as_raw())
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(
                luma_max <= 1,
                "{pid} at {x},{y}: gray differs from Pillow by {luma_max}"
            );
        }
    }
}

/// The replay policy (PixelTol::Thumb(2.0)) rests on this: whole-page thumbnails agree to within 1.
#[test]
fn thumbnails_match_pillow_within_one() {
    for (pid, w) in pages().as_object().unwrap() {
        let mine = archaic_recipes_testkit::thumb(&archaic_recipes_testkit::image(pid).to_rgb8());
        let theirs: Vec<u8> = w["thumb"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect();
        let max = mine
            .iter()
            .zip(&theirs)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(max <= 1, "{pid}: thumbnail differs from Pillow by {max}");
    }
}
