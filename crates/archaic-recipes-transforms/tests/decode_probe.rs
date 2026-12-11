//! Measurement, not parity: the `image` crate's JPEG decode (zune-jpeg) is not bit-exact with Pillow's
//! libjpeg-turbo, and we accept that. This pins the observed bounds so a decoder change that makes it worse is caught.
//! Measured on the 12 fixture pages (all 4:2:0): max abs 4 per RGB channel on ~3% of pixels, 1 on luma,
//! 1 on the 16x16 thumbnails. Compares to fixtures/bne/oracle/decode.json (oracle/pilvec.py).
use archaic_recipes_transforms::pil;
use serde_json::Value;

#[test]
fn jpeg_decode_stays_within_measured_bounds_of_pillow() {
    let path = archaic_recipes_testkit::bne().join("oracle/decode.json");
    let want: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    for (pid, w) in want.as_object().unwrap() {
        let im = archaic_recipes_testkit::image(pid).to_rgb8();
        assert_eq!(
            [u64::from(im.width()), u64::from(im.height())],
            [w["w"].as_u64().unwrap(), w["h"].as_u64().unwrap()],
            "{pid} size"
        );
        let (cx, cy) = (im.width() / 2 - 32, im.height() / 2 - 32);
        let mine = pil::crop_clamped(
            &im,
            cx.into(),
            cy.into(),
            i64::from(cx) + 64,
            i64::from(cy) + 64,
        );
        let theirs: Vec<u8> = w["sample"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect();
        let rgb_max = mine
            .as_raw()
            .iter()
            .zip(&theirs)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(rgb_max <= 4, "{pid}: RGB differs from Pillow by {rgb_max}");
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
            "{pid}: gray differs from Pillow by {luma_max}"
        );
    }
}
