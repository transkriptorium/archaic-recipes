//! One real run in a process of its own: pages are decoded, tiles cut and encoded, and the process's peak memory is held against the budget's.
//! `cargo test -p archaic-recipes-run --test memory -- --nocapture` prints both.
#![cfg(target_os = "linux")]
use archaic_recipes_core::{PortType, Recipe, ServiceSig, check};
use archaic_recipes_run::transform::{Applied, Deps, Ports};
use archaic_recipes_run::{
    Budget, Item, Items, Needs, OutputWriter, PageInput, RunOptions, ServiceMap, TransformSet,
    UsageEvent, UsageSink, Value, catalogue, run_with,
};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream;
use image::{ImageFormat, RgbImage};
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::sync::Arc;

const MIB: u64 = 1 << 20;
const TILES: u32 = 24;

struct Cut;
struct Page {
    pixels: RgbImage,
    list: Vec<Item>,
}

fn file(ins: &Ports) -> &Bytes {
    let Some(Value::Image(b)) = ins.get("image") else {
        panic!("no image")
    };
    b
}

fn encode(i: &RgbImage) -> Vec<u8> {
    let mut b = Cursor::new(vec![]);
    i.write_to(&mut b, ImageFormat::Png).unwrap();
    b.into_inner()
}

impl Items for Page {
    fn list(&self) -> &[Item] {
        &self.list
    }
    fn make(&self, place: usize) -> Result<Option<Value>, String> {
        let h = self.pixels.height() / TILES;
        let (y, w) = (h * place as u32, self.pixels.width());
        let tile = image::imageops::crop_imm(&self.pixels, 0, y, w, h).to_image();
        Ok(Some(Value::Image(Arc::new(encode(&tile).into()))))
    }
}

impl TransformSet for Cut {
    fn signatures(&self) -> BTreeMap<String, ServiceSig> {
        let port = |n: &str| [(n.to_string(), PortType::Image)].into();
        let sig = ServiceSig {
            inputs: port("image"),
            outputs: port("tiles"),
        };
        [("test.cut".to_string(), sig)].into()
    }
    fn many(&self, _: &str) -> BTreeSet<String> {
        ["tiles".to_string()].into()
    }
    fn needs(&self, _: &str, ins: &Ports, _: &Json) -> Result<Needs, String> {
        let f = file(ins);
        let (w, h) = image::ImageReader::with_format(Cursor::new(f), ImageFormat::Png)
            .into_dimensions()
            .map_err(|e| e.to_string())?;
        let pixels = u64::from(w) * u64::from(h) * 3;
        Ok(Needs {
            page: f.len() as u64 + pixels,
            // its pixels and its PNG, whose buffer doubles as it grows
            items: vec![3 * pixels / u64::from(TILES); TILES as usize],
        })
    }
    fn start(&self, _: &str, ins: &Ports, _: &Json, _: &Deps) -> Result<Arc<dyn Items>, String> {
        let pixels = image::load_from_memory(file(ins)).map_err(|e| e.to_string())?;
        let item = |i: u32| Item {
            id: i.to_string(),
            fields: Default::default(),
        };
        Ok(Arc::new(Page {
            pixels: pixels.into_rgb8(),
            list: (0..TILES).map(item).collect(),
        }))
    }
    fn apply(
        &self,
        _: &str,
        _: &Ports,
        _: &Json,
        _: &Deps,
        _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
    ) -> Result<Applied, String> {
        unreachable!()
    }
}

/// Throws everything away, as a disk that takes it does.
struct Away;
impl OutputWriter for Away {
    fn write<'a>(
        &'a self,
        _: &'a str,
        _: &'a BTreeMap<String, Value>,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn write_file<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: Bytes,
    ) -> BoxFuture<'a, std::io::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

struct Null;
impl UsageSink for Null {
    fn record(&self, _: UsageEvent) {}
}

fn status(key: &str) -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let l = s.lines().find(|l| l.starts_with(key)).unwrap();
    l.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() * 1024
}

#[tokio::test(flavor = "multi_thread")]
async fn the_process_stays_within_what_is_reserved() {
    // 60 MiB of pixels, noisy enough that the PNGs do not vanish
    let mut seed = 1u32;
    let img = RgbImage::from_fn(5200, 4032, |x, y| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        image::Rgb([
            (x / 21) as u8 ^ (seed as u8 & 15),
            (y / 16) as u8,
            (seed >> 8) as u8 & 7,
        ])
    });
    let file = Bytes::from(encode(&img));
    drop(img);
    let r = Recipe::from_yaml("name: t\nversion: 1\nmeter: page\ninputs: [{name: image, type: image}]\noutputs: [{name: tiles, type: files, wire: cut.tiles}]\nnodes:\n  - {id: cut, name: test.cut, concurrency: 8, inputs: {image: input.image}, outputs: {tiles: image}}\n").unwrap();
    let plan = check(&r, &catalogue(&Cut)).unwrap();
    // each page has a file of its own, as from a disk
    let pages = stream::iter((0..6).map(|i| {
        PageInput {
            id: format!("p{i}"),
            inputs: [(
                "image".to_string(),
                Value::Image(Arc::new(Bytes::copy_from_slice(&file))),
            )]
            .into(),
        }
    }));
    let budget = Budget::new(450 * MIB);
    // from here the kernel counts the peak anew
    if let Err(e) = std::fs::write("/proc/self/clear_refs", "5") {
        eprintln!("SKIPPED: the memory peak cannot be reset here: {e}");
        return;
    }
    let before = status("VmRSS:");
    let options = RunOptions {
        budget: budget.clone(),
        ..Default::default()
    };
    let map = ServiceMap::default();
    let sum = run_with(
        Arc::new(Cut),
        &plan,
        pages,
        &map,
        Arc::new(Null),
        &Away,
        options,
    )
    .await;
    let (process, reserved) = (status("VmHWM:") - before, budget.peak());
    assert_eq!((sum.pages_ok, sum.items["cut"].0), (6, 6 * TILES as usize));
    assert_eq!(budget.reserved(), 0);
    println!(
        "process peak {} MiB, reserved peak {} MiB, budget {} MiB, waited {} ms",
        process / MIB,
        reserved / MIB,
        budget.total() / MIB,
        sum.waited_ms
    );
    // all six pages at once would take three times this
    assert!(process <= budget.total());
}
