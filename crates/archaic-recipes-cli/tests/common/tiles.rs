//! A toy transform set for the tests of `files`, `text` and `tsdo` outputs.
//! `test.tiles` cuts an image into tiles 10 pixels wide, so its width gives their number; `fail` lists tiles that fail, `invert` changes every tile's bytes, `ms` is what a tile takes.
//! `test.note` gives the image's size as text; `test.doc` passes a page document on. `test.pool`, `test.two`, `test.crop`, `test.names` and `test.model` are
//! only there to be described or refused.
use archaic_recipes_core::{PortType, TransformSig, chat::ChatClient};
use archaic_recipes_run::transform::{Applied, Deps, Ports};
use archaic_recipes_run::{AnyTsdo, Item, Items, Needs, TransformSet, TsdoDoc, Value};
use image::{ImageFormat, RgbImage};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::sync::Arc;

pub struct Tiles;

pub fn png(w: u32, h: u32) -> Vec<u8> {
    encode(&RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([x as u8, y as u8, 7])
    }))
}

fn encode(i: &RgbImage) -> Vec<u8> {
    let mut b = Cursor::new(vec![]);
    i.write_to(&mut b, ImageFormat::Png).unwrap();
    b.into_inner()
}

fn decode(ins: &Ports) -> Result<RgbImage, String> {
    let Some(Value::Image(b)) = ins.get("image") else {
        return Err("no image".into());
    };
    let i = image::load_from_memory(b).map_err(|e| e.to_string())?;
    Ok(i.into_rgb8())
}

struct Page {
    image: RgbImage,
    list: Vec<Item>,
    params: Json,
}

impl Items for Page {
    fn list(&self) -> &[Item] {
        &self.list
    }
    fn make(&self, place: usize) -> Result<Option<Value>, String> {
        let fail = self.params["fail"].as_array();
        if fail.is_some_and(|f| f.contains(&json!(place))) {
            return Err(format!("tile {place} is broken"));
        }
        let ms = self.params["ms"].as_u64().unwrap_or(0);
        std::thread::sleep(std::time::Duration::from_millis(ms));
        let (x, h) = (place as u32 * 10, self.image.height());
        let mut tile = image::imageops::crop_imm(&self.image, x, 0, 10, h).to_image();
        if self.params["invert"] == true {
            image::imageops::invert(&mut tile);
        }
        Ok(Some(Value::Image(Arc::new(encode(&tile).into()))))
    }
}

struct Doc(Vec<u8>);

impl AnyTsdo for Doc {
    fn to_json(&self) -> Result<Vec<u8>, String> {
        Ok(self.0.clone())
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl TransformSet for Tiles {
    fn signatures(&self) -> BTreeMap<String, TransformSig> {
        let port = |n: &str, t| (n.to_string(), t);
        let image = port("image", PortType::Image);
        let sig = |ins: Vec<_>, out| TransformSig {
            inputs: BTreeMap::from_iter(ins),
            outputs: [out].into(),
        };
        [
            (
                "test.tiles".into(),
                sig(vec![image.clone()], port("tiles", PortType::Image)),
            ),
            (
                "test.note".into(),
                sig(vec![image.clone()], port("note", PortType::Text)),
            ),
            (
                "test.size".into(),
                sig(vec![image.clone()], port("size", PortType::Json)),
            ),
            (
                "test.doc".into(),
                sig(
                    vec![image, port("page", PortType::Tsdo)],
                    port("page", PortType::Tsdo),
                ),
            ),
            (
                "test.pool".into(),
                sig(
                    vec![port("lines", PortType::Pool)],
                    port("lines", PortType::Pool),
                ),
            ),
            (
                "test.two".into(),
                sig(
                    vec![port("a", PortType::Image), port("b", PortType::Image)],
                    port("note", PortType::Text),
                ),
            ),
            (
                "test.crop".into(),
                sig(
                    vec![port("image", PortType::Image)],
                    port("crop", PortType::Image),
                ),
            ),
            (
                "test.names".into(),
                sig(
                    vec![port("image", PortType::Image)],
                    port("source", PortType::Json),
                ),
            ),
            (
                "test.model".into(),
                sig(
                    vec![port("image", PortType::Image)],
                    port("note", PortType::Text),
                ),
            ),
            (
                "test.alto".into(),
                sig(
                    vec![port("image", PortType::Image)],
                    port("page", PortType::Doc),
                ),
            ),
        ]
        .into()
    }
    fn many(&self, name: &str) -> BTreeSet<String> {
        BTreeSet::from_iter((name == "test.tiles").then(|| "tiles".to_string()))
    }
    fn is_model(&self, name: &str) -> bool {
        name == "test.model"
    }
    fn options(&self, name: &str) -> Option<Json> {
        (name == "test.tiles").then(|| {
            json!({
                "type": "object",
                "properties": {
                    "fail": {"type": "array", "items": {"type": "integer"}, "description": "Tiles that fail"},
                    "invert": {"type": "boolean", "default": false},
                    "ms": {"type": "integer"}
                },
                "additionalProperties": false
            })
        })
    }
    fn needs(&self, _: &str, ins: &Ports, _: &Json) -> Result<Needs, String> {
        let Some(Value::Image(b)) = ins.get("image") else {
            return Err("no image".into());
        };
        let header = image::ImageReader::with_format(Cursor::new(&**b), ImageFormat::Png);
        let (w, h) = header.into_dimensions().map_err(|e| e.to_string())?;
        Ok(Needs {
            // the pixels, and the decoder's copy of them
            page: u64::from(w * h * 6),
            // a tile's pixels and its PNG
            items: vec![u64::from(h * 60); w as usize / 10],
        })
    }
    fn start(
        &self,
        _: &str,
        ins: &Ports,
        params: &Json,
        _: &Deps,
    ) -> Result<Arc<dyn Items>, String> {
        let image = decode(ins)?;
        let item = |i| Item {
            id: format!("t{i}"),
            fields: json!({"tile": i}).as_object().unwrap().clone(),
        };
        Ok(Arc::new(Page {
            list: (0..image.width() / 10).map(item).collect(),
            image,
            params: params.clone(),
        }))
    }
    fn apply(
        &self,
        name: &str,
        ins: &Ports,
        _: &Json,
        _: &Deps,
        _: Option<&dyn ChatClient>,
    ) -> Result<Applied, String> {
        let (port, v) = match (name, ins.get("page")) {
            ("test.doc", Some(Value::Tsdo(d))) => {
                let page = d.page(|_, b| Ok(Arc::new(Doc(b.to_vec()))))?;
                ("page", Value::Tsdo(Arc::new(TsdoDoc::from_page(page))))
            }
            ("test.alto", _) => ("page", Value::Alto(Arc::new("<alto/>".to_string().into()))),
            _ => {
                let (w, h) = decode(ins)?.dimensions();
                match name {
                    "test.size" => ("size", Value::Json(Arc::new(json!({"w": w, "h": h})))),
                    _ => ("note", Value::Text(Arc::new(format!("{w} x {h}")))),
                }
            }
        };
        Ok(([(port.to_string(), v)].into(), None, None))
    }
}
