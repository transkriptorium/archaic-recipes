mod common;
use archaic_recipes_transforms::{Provenance, finalise};
use common::{repo, without_documented_textblock_type, xsd_errors};
use std::collections::BTreeSet;

/// Same pin as FIXED_DATE in oracle/record_fixtures.py.
const DATE: &str = "2026-01-01T00:00:00";

fn prov(ids: &[&str]) -> Provenance {
    Provenance {
        date: DATE.into(),
        pero_line_ids: ids.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn finalise_matches_python_oracle() {
    let fx = repo().join("fixtures/bne");
    let mut n = 0;
    for e in std::fs::read_dir(fx.join("oracle")).unwrap() {
        let name = e.unwrap().file_name().into_string().unwrap();
        let Some(pid) = name.strip_suffix(".merged.alto.xml") else {
            continue;
        };
        let pero: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(fx.join(format!("recorded/{pid}.pero.json"))).unwrap(),
        )
        .unwrap();
        // The recorder marks every third PERO line id.
        let ids: BTreeSet<String> = pero["ids"]
            .as_array()
            .unwrap()
            .iter()
            .step_by(3)
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let merged =
            std::fs::read_to_string(fx.join(format!("oracle/{pid}.merged.alto.xml"))).unwrap();
        let want =
            std::fs::read_to_string(fx.join(format!("oracle/{pid}.finalised.alto.xml"))).unwrap();
        let got = finalise(
            &merged,
            &Provenance {
                date: DATE.into(),
                pero_line_ids: ids,
            },
        )
        .unwrap();
        assert!(
            got == want,
            "{pid}: finalise differs from the Python oracle"
        );
        match xsd_errors(&got) {
            Some(errs) => {
                let errs = without_documented_textblock_type(errs);
                assert!(errs.is_empty(), "{pid}: {errs:?}");
            }
            None if std::env::var_os("CI").is_some() => panic!("xmllint is missing but CI is set"),
            None => eprintln!("SKIPPED xsd for {pid}: xmllint is not installed"),
        }
        n += 1;
    }
    assert_eq!(n, 12);
}

#[test]
fn finalise_is_idempotent_and_marks_lines() {
    let line = |id: &str| format!("<TextLine ID=\"{id}\"/>");
    let alto = format!(
        "<?xml version='1.0' encoding='UTF-8'?>\n<alto><Description><Processing><processingDateTime>d</processingDateTime>\
         <processingSoftware><softwareName>PERO OCR</softwareName></processingSoftware></Processing></Description>{}{}</alto>",
        line("a"),
        line("b")
    );
    let once = finalise(&alto, &prov(&["a"])).unwrap();
    assert!(once.contains(r#"<TextLine ID="a" PROCESSINGREFS="proc_pero"/>"#));
    assert!(once.contains(r#"<TextLine ID="b"/>"#));
    assert!(
        once.contains(r#"<Processing ID="proc_qwen">"#)
            && once.contains(r#"<Processing ID="proc_pero">"#)
    );
    assert_eq!(finalise(&once, &prov(&["a"])).unwrap(), once);
}
