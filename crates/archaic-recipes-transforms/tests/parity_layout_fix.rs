//! layout_fix against the Python oracle. Tier 1 (no layout service) runs on the committed `layoutfix_t1` oracle (oracle/record_layoutfix_t1.py).
//! Tier 2 and the per-part dumps need `oracle/record_fixtures.py --layoutfix` run on the GPU host: they skip with a message until
//! `oracle/<pid>.layoutfix.stats.json` exists, and fail on a half-recorded set.
use archaic_recipes_transforms::{
    LayoutClient, LayoutFixParams, Part, Region, layout_fix, layout_fix_until,
};
use std::path::PathBuf;
use std::sync::Mutex;
mod common;
use common::repo;

fn bne() -> PathBuf {
    repo().join("fixtures/bne")
}

fn pids() -> Vec<String> {
    let sel: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(bne().join("selection.json")).unwrap())
            .unwrap();
    let v: Vec<String> = sel
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            format!(
                "{}__{}__p{:04}",
                c["theme"].as_str().unwrap(),
                c["issue_uuid"].as_str().unwrap(),
                c["page"].as_u64().unwrap()
            )
        })
        .collect();
    assert_eq!(v.len(), 12, "fixtures/bne must hold the 12 recorded pages");
    v
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(bne().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn image(pid: &str) -> image::DynamicImage {
    image::open(bne().join(format!("pages/{pid}.jpg"))).unwrap()
}

/// Returns the recorded layout calls in order; asserts each crop's size and origin against the recorded box.
struct Replay {
    pid: String,
    calls: Vec<serde_json::Value>,
    next: Mutex<usize>,
}

impl Replay {
    fn new(pid: &str) -> Self {
        Replay {
            pid: pid.into(),
            calls: serde_json::from_str(&read(&format!("recorded/{pid}.layoutfix_calls.json")))
                .unwrap(),
            next: Mutex::new(0),
        }
    }
    fn done(&self) {
        assert_eq!(
            *self.next.lock().unwrap(),
            self.calls.len(),
            "{}: unused recorded layout calls",
            self.pid
        );
    }
}

impl LayoutClient for Replay {
    fn regions(
        &self,
        crop: &image::DynamicImage,
        origin: (u32, u32),
    ) -> Result<Vec<Region>, String> {
        let mut n = self.next.lock().unwrap();
        let c = self
            .calls
            .get(*n)
            .unwrap_or_else(|| panic!("{}: layout call {} was never recorded", self.pid, *n));
        *n += 1;
        let b: Vec<u64> = c["box"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap())
            .collect();
        assert_eq!(
            [
                origin.0 as u64,
                origin.1 as u64,
                origin.0 as u64 + u64::from(crop.width()),
                origin.1 as u64 + u64::from(crop.height())
            ],
            [b[0], b[1], b[2], b[3]],
            "{}: layout call {} asks for another box than the Python did",
            self.pid,
            *n - 1
        );
        if let Some(e) = c.get("error") {
            return Err(e.to_string());
        }
        Ok(serde_json::from_value(c["regions"].clone()).unwrap())
    }
}

fn stats_json(s: &archaic_recipes_transforms::LayoutFixStats) -> serde_json::Value {
    serde_json::to_value(&s.counts).unwrap()
}

fn check_stats(
    pid: &str,
    want_file: &str,
    got: &archaic_recipes_transforms::LayoutFixStats,
    halves: &[String],
) {
    let want: serde_json::Value = serde_json::from_str(&read(want_file)).unwrap();
    assert_eq!(stats_json(got), want["stats"], "{pid}: stats");
    assert_eq!(
        serde_json::to_value(halves).unwrap(),
        want["halves"],
        "{pid}: halves"
    );
}

#[test]
fn tier1_matches_python_oracle() {
    for pid in pids() {
        let (out, stats, halves) = layout_fix(
            &read(&format!("oracle/{pid}.merged.alto.xml")),
            &image(&pid),
            None,
            &LayoutFixParams::default(),
        )
        .unwrap();
        assert!(
            out == read(&format!("oracle/{pid}.layoutfix_t1.alto.xml")),
            "{pid}: differs from the Python tier-1 output"
        );
        check_stats(
            &pid,
            &format!("oracle/{pid}.layoutfix_t1.stats.json"),
            &stats,
            &halves,
        );
    }
}

/// None while the tier-2 oracle is unrecorded; panics on a half-recorded page.
fn tier2_recorded(pid: &str) -> bool {
    let b = bne();
    let have = |f: String| b.join(f).exists();
    let files = [
        format!("recorded/{pid}.layoutfix_calls.json"),
        format!("oracle/{pid}.layoutfix.alto.xml"),
        format!("oracle/{pid}.layoutfix.stats.json"),
    ]
    .into_iter()
    .chain(
        ["relabel", "gutter", "orphans", "cleanup"]
            .map(|p| format!("oracle/{pid}.layoutfix.{p}.alto.xml")),
    );
    let missing: Vec<String> = files.filter(|f| !have(f.clone())).collect();
    if missing.len() == 7 {
        assert!(
            std::env::var_os("CI").is_none(),
            "{pid}: layout_fix tier-2 fixtures are missing but CI is set"
        );
        eprintln!(
            "SKIPPED {pid}: layout_fix tier-2 fixtures are not recorded (oracle/record_fixtures.py --layoutfix on the GPU host)"
        );
        return false;
    }
    assert!(
        missing.is_empty(),
        "{pid}: half-recorded tier-2 fixtures, missing {missing:?}"
    );
    true
}

#[test]
fn tier2_parts_match_python() {
    for pid in pids() {
        if !tier2_recorded(&pid) {
            continue;
        }
        let (alto, img) = (read(&format!("oracle/{pid}.merged.alto.xml")), image(&pid));
        for (part, name) in [
            (Part::Relabel, "relabel"),
            (Part::Gutter, "gutter"),
            (Part::Orphans, "orphans"),
            (Part::Cleanup, "cleanup"),
        ] {
            let replay = Replay::new(&pid);
            let got = layout_fix_until(
                &alto,
                &img,
                Some(&replay),
                &LayoutFixParams::default(),
                part,
            )
            .unwrap();
            if part != Part::Relabel && part != Part::Gutter {
                replay.done();
            }
            assert!(
                got == read(&format!("oracle/{pid}.layoutfix.{name}.alto.xml")),
                "{pid}: part `{name}` differs from the Python oracle"
            );
        }
    }
}

#[test]
fn layout_fix_matches_python_oracle() {
    for pid in pids() {
        if !tier2_recorded(&pid) {
            continue;
        }
        let replay = Replay::new(&pid);
        let (out, stats, halves) = layout_fix(
            &read(&format!("oracle/{pid}.merged.alto.xml")),
            &image(&pid),
            Some(&replay),
            &LayoutFixParams::default(),
        )
        .unwrap();
        replay.done();
        assert!(
            out == read(&format!("oracle/{pid}.layoutfix.alto.xml")),
            "{pid}: differs from the Python oracle"
        );
        check_stats(
            &pid,
            &format!("oracle/{pid}.layoutfix.stats.json"),
            &stats,
            &halves,
        );
    }
}

/// The live layout_fix pass output (recorded with tier 2) differs from our oracle only if the layout service answered differently; this just
/// pins the page counters that do not depend on tier 2, so a port that drops pages or orphans is caught before the GPU host is involved.
#[test]
fn live_pass_counts_agree_on_orphans() {
    for pid in pids() {
        let live: serde_json::Value =
            serde_json::from_str(&read(&format!("recorded/{pid}.pass.layout_fix.json"))).unwrap();
        let t1: serde_json::Value =
            serde_json::from_str(&read(&format!("oracle/{pid}.layoutfix_t1.stats.json"))).unwrap();
        for k in ["orphan_lines", "clusters", "content_relabelled"] {
            assert_eq!(live["stats"][k], t1["stats"][k], "{pid}: {k}");
        }
    }
}

/// POINTS rings with their points sorted: shapely's ring start and winding are not ported (see `clip` in gutter.rs), the point set is.
fn ring_sorted(xml: &str) -> String {
    xml.split("POINTS=\"")
        .enumerate()
        .map(|(i, part)| {
            if i == 0 {
                return part.to_string();
            }
            let (pts, rest) = part.split_once('"').unwrap();
            let mut v: Vec<&str> = pts.split(' ').collect();
            v.sort_unstable();
            format!("{}\"{rest}", v.join(" "))
        })
        .collect::<Vec<_>>()
        .join("POINTS=\"")
}

/// The one gutter split we can check: a synthetic page (oracle/record_layoutfix_gutter.py); the fixture pages never split a line.
#[test]
fn gutter_split_matches_python_on_a_synthetic_page() {
    let d = repo().join("crates/archaic-recipes-transforms/tests/data");
    let rd = |f: &str| std::fs::read_to_string(d.join(f)).unwrap();
    let img = image::open(d.join("gutter.jpg")).unwrap();
    let (out, stats, halves) = layout_fix(
        &rd("gutter.in.alto.xml"),
        &img,
        None,
        &LayoutFixParams::default(),
    )
    .unwrap();
    assert!(
        ring_sorted(&out) == ring_sorted(&rd("gutter.out.alto.xml")),
        "differs from the Python output:\n{out}"
    );
    let want: serde_json::Value = serde_json::from_str(&rd("gutter.stats.json")).unwrap();
    assert_eq!(stats_json(&stats), want["stats"]);
    assert_eq!(serde_json::to_value(&halves).unwrap(), want["halves"]);
}

#[test]
fn params_json_overrides_and_rejects_unknown_keys() {
    let p = LayoutFixParams::from_json(&serde_json::json!({"col_evidence": 5, "ext_hratio": [0.5, 2.0], "cleanup": false, "gap_h": 1})).unwrap();
    assert_eq!(
        (p.col_evidence, p.ext_hratio, p.cleanup),
        (5, (0.5, 2.0), false)
    );
    assert_eq!(
        LayoutFixParams::from_json(&serde_json::Value::Null)
            .unwrap()
            .col_evidence,
        3
    );
    assert!(
        LayoutFixParams::from_json(&serde_json::json!({"colevidence": 5}))
            .unwrap_err()
            .contains("unknown")
    );
    assert!(LayoutFixParams::from_json(&serde_json::json!({"t2_cover": "x"})).is_err());
}

/// The tree drops XML comments (and PIs). The Python cannot be the oracle here: `qn()` raises AttributeError on a comment inside a PrintSpace.
/// Pinned so the behaviour is deliberate: a comment between blocks changes nothing but its own presence.
#[test]
fn a_comment_inside_the_printspace_is_dropped_not_fatal() {
    let d = repo().join("crates/archaic-recipes-transforms/tests/data");
    let base = std::fs::read_to_string(d.join("gutter.in.alto.xml")).unwrap();
    let img = image::open(d.join("gutter.jpg")).unwrap();
    let with = base.replace("<TextBlock ID=\"br\"", "<!-- c --><TextBlock ID=\"br\"");
    assert_ne!(with, base);
    let run = |x: &str| {
        layout_fix(x, &img, None, &LayoutFixParams::default())
            .unwrap()
            .0
    };
    assert!(run(&with) == run(&base));
}
