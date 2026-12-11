use archaic_recipes_transforms::{LayoutRegion, alto_merge, alto_to_v4};
use std::collections::BTreeMap;
mod common;
use common::{repo, without_documented_textblock_type, xsd_errors};

const SAMPLE: &str = include_str!("data/sample.pero.xml");
const SAMPLE_ORACLE: &str = include_str!("data/sample.merged.alto.xml");

fn region(label: &str, score: f32, bbox: [f32; 4]) -> LayoutRegion {
    LayoutRegion {
        label: label.into(),
        score,
        bbox,
    }
}

fn sample_raw() -> (Vec<String>, BTreeMap<String, String>) {
    let ids: Vec<String> = ["L0", "L1", "L2"].map(String::from).to_vec();
    let raw = ids
        .iter()
        .zip(["Hola", "BNE", "otra"])
        .map(|(i, t)| (i.clone(), t.to_string()))
        .collect();
    (ids, raw)
}

fn merged(pero: &str, regs: &[LayoutRegion], w: u32, h: u32) -> String {
    let (ids, raw) = sample_raw();
    let (alto, _) = alto_merge(pero, regs, w, h, &ids, &raw).unwrap();
    alto_to_v4(&alto).unwrap()
}

/// Recorded pages: (pid, layout, pero response). Empty while fixtures/bne is unrecorded.
fn fixture_pages() -> Vec<(String, serde_json::Value, serde_json::Value)> {
    let dir = repo().join("fixtures/bne/recorded");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return vec![];
    };
    let mut pids: Vec<String> = rd
        .filter_map(|e| {
            e.ok()?
                .file_name()
                .to_str()?
                .strip_suffix(".layout.json")
                .map(String::from)
        })
        .collect();
    pids.sort();
    let read =
        |p: String| serde_json::from_str(&std::fs::read_to_string(dir.join(p)).unwrap()).unwrap();
    pids.into_iter()
        .map(|p| {
            (
                p.clone(),
                read(format!("{p}.layout.json")),
                read(format!("{p}.pero.json")),
            )
        })
        .collect()
}

fn merge_fixture(layout: &serde_json::Value, pero: &serde_json::Value) -> String {
    let regs: Vec<LayoutRegion> = serde_json::from_value(layout["regions"].clone()).unwrap();
    let ids: Vec<String> = serde_json::from_value(pero["ids"].clone()).unwrap();
    let raw: BTreeMap<String, String> = serde_json::from_value(pero["raw"].clone()).unwrap();
    let (w, h) = (
        pero["W"].as_u64().unwrap() as u32,
        pero["H"].as_u64().unwrap() as u32,
    );
    let (alto, _) = alto_merge(pero["alto"].as_str().unwrap(), &regs, w, h, &ids, &raw).unwrap();
    alto_to_v4(&alto).unwrap()
}

/// The other half of the allowance: every TextBlock@TYPE is mirrored by a TAGREFS entry LT_x resolving to a LayoutTag LABEL == TYPE.
fn assert_textblock_type_mirrored_in_layouttag(xml: &str) {
    use quick_xml::events::Event;
    let mut rd = quick_xml::Reader::from_str(xml);
    let (mut tags, mut blocks) = (BTreeMap::new(), vec![]);
    loop {
        let (Event::Start(e) | Event::Empty(e)) = (match rd.read_event().unwrap() {
            Event::Eof => break,
            ev => ev,
        }) else {
            continue;
        };
        let attr = |k: &str| {
            e.attributes()
                .filter_map(Result::ok)
                .find(|a| a.key.0 == k)
                .map(|a| {
                    a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .unwrap()
                        .into_owned()
                })
        };
        match e.name().0 {
            "LayoutTag" => {
                tags.insert(attr("ID").unwrap(), attr("LABEL").unwrap());
            }
            "TextBlock" => {
                if let Some(t) = attr("TYPE") {
                    blocks.push((
                        attr("ID").unwrap_or_default(),
                        t,
                        attr("TAGREFS").unwrap_or_default(),
                    ));
                }
            }
            _ => {}
        }
    }
    for (id, ty, refs) in blocks {
        let ok = refs
            .split_whitespace()
            .any(|r| r.starts_with("LT_") && tags.get(r) == Some(&ty));
        assert!(
            ok,
            "TextBlock {id} TYPE={ty} has no TAGREFS to a LayoutTag with that LABEL (refs: {refs:?})"
        );
    }
}

#[test]
fn merge_matches_python_oracle() {
    let pages = fixture_pages();
    assert_eq!(
        pages.len(),
        12,
        "fixtures/bne must hold the 12 recorded pages"
    );
    for (pid, layout, pero) in &pages {
        let want = std::fs::read_to_string(
            repo().join(format!("fixtures/bne/oracle/{pid}.merged.alto.xml")),
        )
        .unwrap();
        assert!(
            merge_fixture(layout, pero) == want,
            "{pid}: differs from the Python oracle"
        );
    }
}

#[test]
fn merge_matches_python_on_hand_written_sample() {
    let regs = [
        region("text", 0.9123, [0.0, 0.0, 320.0, 100.0]),
        region("image", 0.5, [-10.0, 200.5, 900.0, 300.5]),
        region("seal", 0.7, [500.0, 500.0, 600.0, 600.0]),
    ];
    assert_eq!(merged(SAMPLE, &regs, 800, 1000), SAMPLE_ORACLE);
}

#[test]
fn merge_clamps_out_of_page_regions() {
    let out = merged(
        SAMPLE,
        &[region("text", 0.9, [-10.0, -10.0, 850.0, 1050.0])],
        800,
        1000,
    );
    assert!(out.contains(r#"POINTS="0,0 799,0 799,999 0,999""#), "{out}");
}

#[test]
fn merge_page_without_lines() {
    let empty = r#"<?xml version="1.0" encoding="UTF-8"?>
<alto xmlns="http://www.loc.gov/standards/alto/ns-v2#"><Description><MeasurementUnit>pixel</MeasurementUnit></Description><Layout><Page ID="p" PHYSICAL_IMG_NR="1" HEIGHT="1000" WIDTH="800"><PrintSpace HPOS="0" VPOS="0" WIDTH="800" HEIGHT="1000"/></Page></Layout></alto>"#;
    let regs = [
        region("text", 0.9, [10.0, 10.0, 200.0, 100.0]),
        region("image", 0.8, [10.0, 300.0, 400.0, 500.0]),
    ];
    let (alto, stats) = alto_merge(empty, &regs, 800, 1000, &[], &BTreeMap::new()).unwrap();
    let out = alto_to_v4(&alto).unwrap();
    assert!(!out.contains("<TextLine"));
    assert!(
        out.contains(r#"<TextBlock TYPE="text""#) && out.contains(r#"<Illustration TYPE="image""#)
    );
    assert_eq!(stats.counts["lines_total"], 0);
    if let Some(errs) = xsd_errors(&out) {
        let errs = without_documented_textblock_type(errs);
        assert!(errs.is_empty(), "{errs:?}");
    }
}

#[test]
fn merged_alto_validates_xsd() {
    let mut docs = vec![("sample".to_string(), SAMPLE_ORACLE.to_string())];
    docs.extend(
        fixture_pages()
            .iter()
            .map(|(p, l, r)| (p.clone(), merge_fixture(l, r))),
    );
    assert_eq!(docs.len(), 13, "sample plus the 12 fixture pages");
    for (name, xml) in &docs {
        assert_textblock_type_mirrored_in_layouttag(xml);
        match xsd_errors(xml) {
            Some(errs) => {
                let errs = without_documented_textblock_type(errs);
                assert!(errs.is_empty(), "{name}: {errs:?}");
            }
            None if std::env::var_os("CI").is_some() => panic!("xmllint is missing but CI is set"),
            None => eprintln!("SKIPPED xsd for {name}: xmllint is not installed"),
        }
    }
}
