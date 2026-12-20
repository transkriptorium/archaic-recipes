//! Bit-for-bit against Pillow 13.0.0 (libjpeg-turbo, ISLOW, fancy upsampling). The fixtures are synthetic;
//! `tests/data/jpeg/gen.py` regenerates them.
use archaic_recipes_run::jpeg::{decode, decode_gray};
use std::path::PathBuf;

const CASES: [&str; 8] = [
    "s420_odd",
    "s420_even",
    "s420_q50",
    "s420_prog",
    "s422_odd",
    "s444_odd",
    "s444_q95",
    "grey_odd",
];

fn read(name: &str, ext: &str) -> Vec<u8> {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/jpeg");
    std::fs::read(d.join(format!("{name}.{ext}"))).unwrap()
}

#[test]
fn rgb_equals_pillow() {
    for n in CASES {
        let im = decode(&read(n, "jpg")).unwrap();
        assert_eq!(im.as_raw(), &read(n, "rgb"), "{n}");
    }
}

#[test]
fn gray_equals_pillow_convert_l() {
    for n in CASES {
        let im = decode_gray(&read(n, "jpg")).unwrap();
        assert_eq!(im.as_raw(), &read(n, "l"), "{n}");
    }
}

#[test]
fn garbage_is_an_error() {
    assert!(decode(b"not a jpeg").is_err());
}
