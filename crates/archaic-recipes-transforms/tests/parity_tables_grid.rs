//! The grid stage of the table pass against the Python (fixtures/bne/oracle/<pid>.tables.grid.json, from oracle/tables_oracle.py):
//! table selection and lines, tightened word boxes, the Qwen column prior, and the geometry helpers of table_matrix.
//! Geometry and tightening start from the grey crop the Python saw (stored as PNG), so they are exact; the JPEG decode of this stack
//! differs from Pillow's by at most the bound asserted in `own_decode_stays_close`, and the requests are matched under Thumb(2.0).
use archaic_recipes_testkit::{ModelCalls, PixelTol, ReplayChat, image, pids, read};
use archaic_recipes_transforms::chat::{ChatClient, ChatReply, ChatRequest};
use archaic_recipes_transforms::pil;
use archaic_recipes_transforms::tables::cv::{self, Img, Plane};
use archaic_recipes_transforms::tables::geom::{self, Line, TmParams, Word};
use archaic_recipes_transforms::tables::prep::{self, Alto, QwenPrior, TableBlock};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use sha2::{Digest, Sha256};

const MODEL: &str = "Qwen/Qwen3-VL-8B-Instruct";
const T_MIN_LINES: usize = 20;

fn oracle(pid: &str) -> Value {
    serde_json::from_str(&read(&format!("oracle/{pid}.tables.grid.json"))).unwrap()
}

fn alto(pid: &str) -> Alto {
    let v: Value = serde_json::from_str(&read(&format!("recorded/{pid}.pass.abbr.json"))).unwrap();
    Alto::parse(v["alto"].as_str().unwrap()).unwrap()
}

fn sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn gray(t: &Value) -> Plane {
    let png = STANDARD.decode(t["crop_png"].as_str().unwrap()).unwrap();
    let g = image::load_from_memory(&png).unwrap().to_luma8();
    Img::from_raw(g.width() as usize, g.height() as usize, g.into_raw())
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap()
}

fn box4(v: &Value) -> [f64; 4] {
    let a = v.as_array().unwrap();
    [f(&a[0]), f(&a[1]), f(&a[2]), f(&a[3])]
}

/// The lines of the oracle as the Rust types, with the word boxes of `boxes` (before or after tightening).
fn lines(t: &Value, boxes: &str) -> Vec<Line> {
    t["lines"]
        .as_array()
        .unwrap()
        .iter()
        .zip(t[boxes].as_array().unwrap())
        .map(|(l, bs)| Line {
            id: l["id"].as_str().unwrap().into(),
            foreign: l["foreign"].as_bool().unwrap(),
            bx: box4(&l["box"]),
            baseline: l["baseline"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| [f(&p[0]), f(&p[1])])
                .collect(),
            words: l["words"]
                .as_array()
                .unwrap()
                .iter()
                .zip(bs.as_array().unwrap())
                .map(|(w, b)| Word {
                    bx: box4(b),
                    text: w["text"].as_str().unwrap().into(),
                    idx: w["idx"].as_u64().unwrap() as usize,
                    tight: false,
                })
                .collect(),
        })
        .collect()
}

fn same(a: f64, b: f64, what: &str) {
    assert!(
        (a - b).abs() <= 1e-9 * (1.0 + b.abs()),
        "{what}: {a} vs {b}"
    );
}

fn same_opt(a: Option<f64>, b: &Value, what: &str) {
    match (a, b.as_f64()) {
        (Some(a), Some(b)) => same(a, b, what),
        (None, None) => {}
        (a, b) => panic!("{what}: {a:?} vs {b:?}"),
    }
}

fn unbits(v: &Value, w: usize, h: usize) -> Plane {
    let s = v.as_str().unwrap();
    let bytes: Vec<u8> = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect();
    Img::from_raw(
        w,
        h,
        (0..w * h)
            .map(|i| (bytes[i / 8] >> (7 - i % 8)) & 1)
            .collect(),
    )
}

fn tables() -> Vec<(String, Value)> {
    pids()
        .into_iter()
        .map(|p| {
            let o = oracle(&p);
            (p, o)
        })
        .collect()
}

#[test]
fn table_selection_and_lines_match() {
    let (mut n_tables, mut n_foreign) = (0, 0);
    for (pid, o) in tables() {
        let a = alto(&pid);
        let blocks = prep::table_blocks(&a, T_MIN_LINES).unwrap();
        let want = o["tables"].as_array().unwrap();
        assert_eq!(blocks.len(), want.len(), "{pid}: table blocks");
        for (b, t) in blocks.iter().zip(want) {
            assert_eq!(b.id, t["id"].as_str().unwrap());
            assert_eq!(
                [b.x, b.y, b.w, b.h],
                ["x", "y", "w", "h"].map(|k| t[k].as_i64().unwrap())
            );
            let got = prep::gather_lines(&a, b).unwrap();
            let exp = lines(t, "boxes_before");
            assert_eq!(got, exp, "{pid} {}: gathered lines", b.id);
            n_tables += 1;
            n_foreign += got.iter().filter(|l| l.foreign).count();
        }
    }
    assert_eq!(n_tables, 9);
    eprintln!("{n_tables} tables, {n_foreign} foreign lines");
}

/// The `foreign` rule and the exclusions on a page built to exercise them: this fixture has no foreign line, so the rule is checked on a hand-made page.
#[test]
fn foreign_lines_follow_the_exclusions() {
    let line = |id: &str, x: i64| {
        format!(
            r#"<TextLine ID="{id}" HPOS="{x}" VPOS="110" WIDTH="40" HEIGHT="20"><String ID="s{id}" HPOS="{x}" VPOS="110" WIDTH="40" HEIGHT="20" CONTENT="w{id}"/></TextLine>"#
        )
    };
    let blk = |id: &str, ty: &str, ls: &str| {
        format!(
            r#"<TextBlock ID="{id}" TYPE="{ty}" HPOS="0" VPOS="0" WIDTH="900" HEIGHT="900">{ls}</TextBlock>"#
        )
    };
    let own: String = (0..2)
        .map(|i| line(&format!("o{i}"), 100 + 50 * i))
        .collect();
    let xml = format!(
        r#"<alto><Layout><Page><PrintSpace>{}{}{}{}{}{}{}{}</PrintSpace></Page></Layout></alto>"#,
        blk("t", "table", &own),
        blk("a", "text", &line("in", 120)),
        blk("closing_block_x", "text", &line("closing", 120)),
        blk("b", "table_cell", &line("cell", 120)),
        blk("c", "neighbour_page", &line("nbr", 120)),
        blk("d", "stamp", &line("stamp", 120)),
        blk("e", "text", &line("far", 700)),
        blk("f", "table", &line("tbl2", 120)),
    );
    let a = Alto::parse(&xml).unwrap();
    // the frame is the first block's own text extent
    let mut bl = prep::table_blocks(&a, 2).unwrap();
    assert_eq!(bl.len(), 1);
    bl[0] = TableBlock {
        x: 90,
        y: 100,
        w: 200,
        h: 60,
        ..bl[0].clone()
    };
    let got = prep::gather_lines(&a, &bl[0]).unwrap();
    let ids: Vec<(&str, bool)> = got.iter().map(|l| (l.id.as_str(), l.foreign)).collect();
    assert_eq!(ids, [("o0", false), ("o1", false), ("in", true)]);
}

#[test]
fn tightened_word_boxes_match() {
    let mut total = 0;
    for (pid, o) in tables() {
        for t in o["tables"].as_array().unwrap() {
            let g = gray(t);
            let mut ls = lines(t, "boxes_before");
            let ink = prep::text_ink(&g, &ls).unwrap();
            assert_eq!(
                sha(&ink.d),
                t["text_ink"]["sha256"].as_str().unwrap(),
                "{pid} {}: text ink",
                t["id"]
            );
            let n = prep::tighten(&ink, &mut ls);
            assert_eq!(
                n as u64,
                t["words_tightened"].as_u64().unwrap(),
                "{pid} {}: words tightened",
                t["id"]
            );
            let want = lines(t, "boxes_after");
            for (a, b) in ls.iter().zip(&want) {
                for (p, q) in a.words.iter().zip(&b.words) {
                    assert_eq!(p.bx, q.bx, "{pid} {}: line {}", t["id"], a.id);
                }
            }
            total += n;
        }
        if let Some(a) = o.get("after_pass").filter(|a| !a.is_null()) {
            assert!(
                a["equal"].as_bool().unwrap(),
                "the oracle's tightened boxes must reproduce the recorded pass output"
            );
        }
    }
    assert_eq!(total, 603, "the recorded stats say 603 words tightened");
}

/// Our JPEG decode against Pillow's, on the table crops: the grey bytes may differ by this much, no more.
#[test]
fn own_decode_stays_close() {
    let (mut worst, mut differing, mut all) = (0i32, 0usize, 0usize);
    let (mut same_ink, mut tables_n) = (0, 0);
    let (mut ink_diff, mut ink_all, mut boxes_eq, mut boxes_all, mut box_dev) =
        (0usize, 0usize, 0usize, 0usize, 0f64);
    for (pid, o) in tables() {
        let ts = o["tables"].as_array().unwrap();
        if ts.is_empty() {
            continue;
        }
        let page = image(&pid).to_rgb8();
        for t in ts {
            let b = TableBlock {
                id: String::new(),
                index: 0,
                x: t["x"].as_i64().unwrap(),
                y: t["y"].as_i64().unwrap(),
                w: t["w"].as_i64().unwrap(),
                h: t["h"].as_i64().unwrap(),
            };
            let c = pil::to_gray(&prep::table_crop(&page, &b).unwrap());
            let theirs = gray(t);
            assert_eq!(
                (c.width() as usize, c.height() as usize),
                (theirs.w, theirs.h)
            );
            for (x, y) in c.as_raw().iter().zip(&theirs.d) {
                let d = (i32::from(*x) - i32::from(*y)).abs();
                worst = worst.max(d);
                differing += usize::from(d > 0);
                all += 1;
            }
            // the ink of our decode against the Python's, as a fraction of equal pixels
            let mine = Img::from_raw(theirs.w, theirs.h, c.into_raw());
            let ls = lines(t, "boxes_before");
            let (a, b2) = (
                prep::text_ink(&mine, &ls).unwrap(),
                prep::text_ink(&theirs, &ls).unwrap(),
            );
            same_ink += usize::from(a == b2);
            ink_diff += a.d.iter().zip(&b2.d).filter(|(p, q)| p != q).count();
            ink_all += a.d.len();
            // the tightened word boxes our decode gives, against the Python's
            let (mut l1, l2) = (lines(t, "boxes_before"), lines(t, "boxes_after"));
            prep::tighten(&a, &mut l1);
            for (x, y) in l1.iter().zip(&l2) {
                for (p, q) in x.words.iter().zip(&y.words) {
                    boxes_all += 1;
                    boxes_eq += usize::from(p.bx == q.bx);
                    box_dev = box_dev.max(
                        p.bx.iter()
                            .zip(&q.bx)
                            .map(|(u, v)| (u - v).abs())
                            .fold(0.0, f64::max),
                    );
                }
            }
            tables_n += 1;
        }
    }
    eprintln!(
        "decode: max grey diff {worst}, {differing}/{all} bytes differ, text ink identical on {same_ink}/{tables_n} tables"
    );
    eprintln!(
        "decode: ink pixels differing {ink_diff}/{ink_all}; tightened word boxes equal {boxes_eq}/{boxes_all}, largest deviation {box_dev} px"
    );
    assert!(worst <= 1, "grey bytes may differ by 1, not {worst}");
    assert!(
        ink_diff * 1000 < ink_all,
        "ink differs on more than 0.01% of pixels: {ink_diff}/{ink_all}"
    );
    assert!(
        boxes_eq * 100 >= boxes_all * 99,
        "tightened boxes equal on {boxes_eq}/{boxes_all}"
    );
    assert!(box_dev <= 1.0, "a tightened box moved by {box_dev} px");
}

fn answer_for(pid: &str) -> Option<ReplayChat> {
    ModelCalls::load(pid, "tables").map(|c| ReplayChat::new(c, MODEL, PixelTol::Thumb(2.0)))
}

#[test]
fn qwen_request_matches_the_recording() {
    let mut asked = 0;
    for (pid, o) in tables() {
        let a = alto(&pid);
        let blocks = prep::table_blocks(&a, T_MIN_LINES).unwrap();
        let chat = answer_for(&pid).expect("recorded tables calls");
        if blocks.is_empty() {
            chat.done(); // an empty-tables page records no call and sends none
            continue;
        }
        let page = image(&pid).to_rgb8();
        for (b, t) in blocks.iter().zip(o["tables"].as_array().unwrap()) {
            let crop = prep::table_crop(&page, b).unwrap();
            let ls = prep::gather_lines(&a, b).unwrap();
            let got = prep::qwen_cols(&chat, &crop, &ls); // the replay panics unless the recorded request is the same
            assert_eq!(
                got,
                QwenPrior {
                    k: Some(t["qk"].as_u64().unwrap() as u32),
                    called: true,
                    tokens_in: got.tokens_in,
                    error: false
                },
                "{pid} {}",
                b.id
            );
            asked += 1;
        }
        chat.done();
    }
    assert_eq!(asked, 9);
}

struct Fails;
impl ChatClient for Fails {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        reqs.iter().map(|_| Err("vllm down".into())).collect()
    }
}

struct Says(&'static str);
impl ChatClient for Says {
    fn chat_many(&self, reqs: &[ChatRequest]) -> Vec<Result<ChatReply, String>> {
        reqs.iter()
            .map(|_| {
                Ok(ChatReply {
                    text: self.0.into(),
                    token_ids: vec![],
                    logprobs: vec![],
                    finish_reason: None,
                    prompt_tokens: 7,
                })
            })
            .collect()
    }
}

#[test]
fn qwen_failure_yields_no_prior() {
    let crop = image::RgbImage::new(120, 80);
    let ls = vec![Line {
        id: "l".into(),
        foreign: false,
        bx: [1.0, 1.0, 50.0, 20.0],
        baseline: vec![],
        words: vec![],
    }];
    // a failed request: no prior, one error, no call counted
    assert_eq!(
        prep::qwen_cols(&Fails, &crop, &ls),
        QwenPrior {
            k: None,
            called: false,
            tokens_in: 0,
            error: true
        }
    );
    // an answer that does not parse: no prior, the call and its tokens are counted, no error
    for bad in ["not json", r#"{"cols": 3}"#, ""] {
        assert_eq!(
            prep::qwen_cols(&Says(bad), &crop, &ls),
            QwenPrior {
                k: None,
                called: true,
                tokens_in: 7,
                error: false
            },
            "{bad}"
        );
    }
    assert_eq!(
        prep::qwen_cols(
            &Says(r#"{"columns": 4, "boundaries": [1, 2, 3]}"#),
            &crop,
            &ls
        )
        .k,
        Some(4)
    );
}

fn p() -> TmParams {
    TmParams::default()
}

fn check_lines_fns(c: &Value, ls: &[Line], w: usize, what: &str) {
    let mh = c["mh"].as_f64().unwrap_or_else(|| geom::mh(ls));
    same_opt(
        geom::slant_words(ls, w, c["h"].as_u64().unwrap_or(0) as usize, &p()),
        &c["slant_words"],
        &format!("{what} slant_words"),
    );
    let (cv_, n) = geom::curvature(ls, w, mh, &p());
    same(cv_, f(&c["curvature"][0]), &format!("{what} curvature"));
    assert_eq!(n as u64, c["curvature"][1].as_u64().unwrap());
    same(
        geom::pitch(ls, mh),
        f(&c["pitch"]),
        &format!("{what} pitch"),
    );
    let pts = |v: &Vec<Vec<(f64, f64)>>| -> Vec<Vec<[f64; 2]>> {
        v.iter()
            .map(|r| r.iter().map(|q| [q.0, q.1]).collect())
            .collect()
    };
    let want = |v: &Value| -> Vec<Vec<[f64; 2]>> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|r| {
                r.as_array()
                    .unwrap()
                    .iter()
                    .map(|q| [f(&q[0]), f(&q[1])])
                    .collect()
            })
            .collect()
    };
    assert_eq!(
        pts(&geom::row_points(ls, mh, &p())),
        want(&c["row_points"]),
        "{what} row_points"
    );
    assert_eq!(
        pts(&geom::line_points(ls, &p())),
        want(&c["line_points"]),
        "{what} line_points"
    );
}

#[test]
fn geometry_matches_the_oracle() {
    let mut seen = std::collections::BTreeMap::<&str, usize>::new();
    for (pid, o) in tables() {
        for t in o["tables"].as_array().unwrap() {
            let what = format!("{pid} {}", t["id"]);
            let g = &t["geom"];
            let gr = gray(t);
            let (w, h) = (gr.w, gr.h);
            let ls = lines(t, "boxes_after");
            let mh = geom::mh(&ls);
            same(mh, f(&g["mh"]), &format!("{what} mh"));
            // the ink, its slant, and the rotated rules the lattice test reads (_build_dw)
            let blk = (((p().bin_block_frac * mh) as i64 | 1).max(15)) as usize;
            let mut ink = cv::adaptive_threshold_gaussian_inv(&gr, blk, p().bin_c).unwrap();
            ink.d.iter_mut().for_each(|v| *v = u8::from(*v > 0));
            assert_eq!(
                sha(&ink.d),
                g["ink"]["sha256"].as_str().unwrap(),
                "{what} ink"
            );
            let sl = geom::slant(&ink, &p()).unwrap();
            same(sl, f(&g["slant_ink"]), &format!("{what} slant"));
            let m = cv::rotation_matrix_2d((w as f64 / 2.0, h as f64 / 2.0), sl, 1.0);
            let ink0 = cv::warp_affine_nearest(&ink, &m, w, h);
            assert_eq!(
                sha(&ink0.d),
                g["ink0"]["sha256"].as_str().unwrap(),
                "{what} ink0"
            );
            let rule_h = ((p().hrule_frac * w as f64) as usize).max(3);
            let rule_v =
                ((p().vrule_min_lh * mh) as usize).max((p().vrule_frac * h as f64) as usize);
            let hr0 = cv::morph_open(&cv::morph_close(&ink0, 3, 1), rule_h, 1);
            let vr0 = cv::morph_open(&cv::morph_close(&ink0, 1, 3), 1, rule_v);
            assert_eq!(
                sha(&hr0.d),
                g["hr0"]["sha256"].as_str().unwrap(),
                "{what} hr0"
            );
            assert_eq!(
                sha(&vr0.d),
                g["vr0"]["sha256"].as_str().unwrap(),
                "{what} vr0"
            );
            let lat = geom::lattice(&hr0, &vr0, mh, &p());
            assert_eq!(lat.is_some(), !g["lattice"].is_null(), "{what} lattice");
            *seen.entry("lattice").or_default() += usize::from(lat.is_some());
            // lines helpers
            let mut c = g.clone();
            c["h"] = h.into();
            check_lines_fns(&c, &ls, w, &what);
            // the fields
            let probe = |fld: &Value, dy: &dyn Fn(f64, f64) -> f64, nm: &str| {
                let (xs, ys) = (fld["xs"].as_array().unwrap(), fld["ys"].as_array().unwrap());
                let d = fld["dy"].as_array().unwrap();
                for (j, y) in ys.iter().enumerate() {
                    for (i, x) in xs.iter().enumerate() {
                        same(
                            dy(f(x), f(y)),
                            f(&d[j][i]),
                            &format!("{what} {nm} dy({x},{y})"),
                        );
                    }
                }
            };
            match (&g["drift"], geom::drift_field(&gr, &ls, mh, &p()).unwrap()) {
                (Value::Null, None) => {}
                (want, Some(got)) => {
                    same(got.range, f(&want["range"]), &format!("{what} drift range"));
                    same(got.gain, f(&want["third"]), &format!("{what} drift gain"));
                    same(got.pitch, f(&want["pitch"]), &format!("{what} drift pitch"));
                    probe(want, &|x, y| got.dy(x, y), "drift");
                    *seen.entry("drift").or_default() += 1;
                }
                (w, got) => panic!("{what} drift: {w:?} vs {}", got.is_some()),
            }
            match (&g["chain"], geom::chain_field(&gr, &ls, mh, &p()).unwrap()) {
                (Value::Null, None) => *seen.entry("chain_none").or_default() += 1,
                (want, Some(got)) => {
                    same(got.range, f(&want["range"]), &format!("{what} chain range"));
                    same(got.pitch, f(&want["pitch"]), &format!("{what} chain pitch"));
                    let links: Vec<[f64; 4]> =
                        want["third"].as_array().unwrap().iter().map(box4).collect();
                    assert_eq!(got.links.len(), links.len(), "{what} links");
                    for (a, b) in got.links.iter().zip(&links) {
                        assert_eq!(
                            [a.0 as f64, a.1 as f64, a.2 as f64],
                            [b[0], b[1], b[2]],
                            "{what} link"
                        );
                        same(a.3, b[3], &format!("{what} link offset"));
                    }
                    probe(want, &|x, y| got.dy(x, y), "chain");
                    *seen.entry("chain").or_default() += 1;
                }
                (w, got) => panic!("{what} chain: {w:?} vs {}", got.is_some()),
            }
        }
    }
    eprintln!("geometry compared: {seen:?}");
    assert_eq!(seen["chain"] + seen["chain_none"], 9);
    assert_eq!(seen["drift"], 9);
}

#[test]
fn synthetic_geometry_matches_the_oracle() {
    let first = pids()
        .into_iter()
        .map(|p| oracle(&p))
        .find(|o| !o["synthetic"].is_null())
        .unwrap();
    let s = &first["synthetic"];
    for r in s["runs"].as_array().unwrap() {
        let mask: Vec<bool> = r["mask"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap() != 0)
            .collect();
        let want: Vec<(usize, usize)> = r["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p[0].as_u64().unwrap() as usize,
                    p[1].as_u64().unwrap() as usize,
                )
            })
            .collect();
        assert_eq!(geom::runs(&mask), want);
    }
    let (mut some, mut none) = (0, 0);
    for c in s["lattice"].as_array().unwrap() {
        let (w, h) = (
            c["w"].as_u64().unwrap() as usize,
            c["h"].as_u64().unwrap() as usize,
        );
        let got = geom::lattice(
            &unbits(&c["hr"], w, h),
            &unbits(&c["vr"], w, h),
            f(&c["mh"]),
            &p(),
        );
        match (&c["result"], got) {
            (Value::Null, None) => none += 1,
            (want, Some((ys, xs))) => {
                let v = |x: &Value| -> Vec<f64> { x.as_array().unwrap().iter().map(f).collect() };
                assert_eq!((ys, xs), (v(&want[0]), v(&want[1])));
                some += 1;
            }
            (w, g) => panic!("lattice: {w} vs {g:?}"),
        }
    }
    assert!(
        some >= 2 && none >= 1,
        "synthetic lattices: {some} found, {none} refused"
    );
    for c in s["lattice_cells"].as_array().unwrap() {
        let words: Vec<(bool, [f64; 4])> = c["words"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (!w[0].as_str().unwrap().trim().is_empty(), box4(&w[1])))
            .collect();
        let v = |x: &Value| -> Vec<f64> { x.as_array().unwrap().iter().map(f).collect() };
        let (ys, xs, g) = geom::lattice_cells(
            &words,
            &v(&c["ys_in"]),
            &v(&c["xs_in"]),
            c["w"].as_u64().unwrap() as usize,
            c["h"].as_u64().unwrap() as usize,
        );
        assert_eq!((ys, xs), (v(&c["ys"]), v(&c["xs"])));
        let want: Vec<(usize, usize, Vec<usize>)> = c["cells"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e[0].as_u64().unwrap() as usize,
                    e[1].as_u64().unwrap() as usize,
                    e[2].as_array()
                        .unwrap()
                        .iter()
                        .map(|i| i.as_u64().unwrap() as usize)
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            g.into_iter()
                .map(|((r, c), v)| (r, c, v))
                .collect::<Vec<_>>(),
            want
        );
    }
    for c in s["slant"].as_array().unwrap() {
        let ink = unbits(
            &c["ink"],
            c["w"].as_u64().unwrap() as usize,
            c["h"].as_u64().unwrap() as usize,
        );
        same(
            geom::slant(&ink, &p()).unwrap(),
            f(&c["result"]),
            "synthetic slant",
        );
    }
    for c in s["lines"].as_array().unwrap() {
        let ls: Vec<Line> = c["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| Line {
                id: String::new(),
                foreign: false,
                bx: box4(&l["box"]),
                baseline: l["baseline"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|q| [f(&q[0]), f(&q[1])])
                    .collect(),
                words: l["words"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .map(|(i, w)| Word {
                        bx: box4(&w["box"]),
                        text: w["text"].as_str().unwrap().into(),
                        idx: i,
                        tight: false,
                    })
                    .collect(),
            })
            .collect();
        let mut c = c.clone();
        c["h"] = 480.into();
        check_lines_fns(&c, &ls, 600, "synthetic lines");
    }
}

#[test]
fn book_template_params_are_rejected() {
    use archaic_recipes_transforms::tables::reject_book_template;
    assert!(reject_book_template(["T_MIN_LINES", "TM_MAX_SKEW"]).is_ok());
    for k in [
        "TABLE_BOOK_K",
        "book_k",
        "BOOK_GRID",
        "book_pad",
        "TABLE_SAUVOLA",
    ] {
        let e = reject_book_template(["T_MIN_LINES", k])
            .unwrap_err()
            .to_string();
        assert!(e.contains(k) && e.contains("not ported"), "{k}: {e}");
    }
}
