//! Which image goes with which page document: by the name before the suffix.
use std::collections::{BTreeMap, BTreeSet};

/// `s` with each accented letter as one character: one disk stores `á` so, another as a letter and its accent, and both are the same name.
pub fn nfc(s: &str) -> String {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc()
        .normalize(s)
        .into_owned()
}

/// Two names with one key may be one file: on some disks neither case nor the way an accent is stored makes a difference.
pub fn same_file_key(name: &str) -> String {
    nfc(name).to_lowercase()
}

/// `name` without `suffix`, whatever the case of the suffix.
fn cut<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    let (stem, end) = name.split_at_checked(name.len().checked_sub(suffix.len())?)?;
    end.eq_ignore_ascii_case(suffix).then_some(stem)
}

/// The names a page document has beside its image, best first; the engine does not read them, the host's reader goes by the suffix.
pub const SUFFIXES: [&str; 4] = [".tsdo.json", ".tsdo.cbor", ".alto.xml", ".page.xml"];
/// The place of `.alto.xml` among them.
pub const ALTO: usize = 2;
/// More names that count where the user said that page documents are.
const PLAIN: [&str; 2] = [".json", ".cbor"];

#[derive(Debug, Default, PartialEq)]
pub struct Paired {
    /// Page id, image name, document name.
    pub pages: Vec<(String, Option<String>, Option<String>)>,
    /// Images without a document and documents without an image.
    pub unpaired: Vec<String>,
    pub warnings: Vec<String>,
}

/// The page id of a document's name and how good its suffix is (0 is best); None for any other file.
pub fn document(name: &str, plain: bool) -> Option<(&str, usize)> {
    // the summary of a run, not a page
    if name.eq_ignore_ascii_case("summary.json") {
        return None;
    }
    let more: &[&str] = if plain { &PLAIN } else { &[] };
    let mut all = SUFFIXES.iter().chain(more).enumerate();
    all.find_map(|(i, s)| Some((cut(name, s)?, i)))
        .filter(|(id, _)| !id.is_empty())
}

/// Each page id with its image: the first of those that share one.
fn by_image(images: &[String], warnings: &mut Vec<String>) -> Vec<(String, String)> {
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for n in images {
        let Some((id, _)) = n.rsplit_once('.') else {
            continue;
        };
        if seen.insert(id) {
            out.push((id.to_string(), n.clone()));
        } else {
            warnings.push(format!(
                "{n} has the same page id as another image and is ignored"
            ));
        }
    }
    out
}

/// Each page id (as `nfc` writes it) with its document: the one with the best suffix.
fn by_document(
    partners: &[String],
    plain: bool,
    warnings: &mut Vec<String>,
) -> BTreeMap<String, String> {
    let mut all: BTreeMap<String, Vec<(usize, &String)>> = BTreeMap::new();
    for n in partners {
        if let Some((id, rank)) = document(n, plain) {
            all.entry(nfc(id)).or_default().push((rank, n));
        }
    }
    all.into_iter()
        .map(|(id, mut names)| {
            names.sort();
            let first = names[0].1.clone();
            if names.len() > 1 {
                let rest: Vec<_> = names[1..].iter().map(|n| n.1.as_str()).collect();
                warnings.push(format!("{first} is used and {} ignored", rest.join(", ")));
            }
            (id, first)
        })
        .collect()
}

/// Images and documents by page id, in the order of the images; the id is spelled as the image's name. `plain`: `.json` and `.cbor` count as documents
/// too. Two images whose names differ only in how an accent is stored are an error: nobody can tell which one a document belongs to.
pub fn pair(images: &[String], partners: &[String], plain: bool) -> Result<Paired, String> {
    let mut p = Paired::default();
    let mut ids: BTreeMap<String, String> = BTreeMap::new();
    let mut docs = by_document(partners, plain, &mut p.warnings);
    for (id, image) in by_image(images, &mut p.warnings) {
        let key = nfc(&id);
        if let Some(other) = ids.insert(key.clone(), image.clone()) {
            return Err(format!(
                "{other} and {image}: the same name, with its accents stored in two ways; rename or remove one"
            ));
        }
        match docs.remove(&key) {
            Some(d) => p.pages.push((id, Some(image), Some(d))),
            None => p.unpaired.push(image),
        }
    }
    p.unpaired.extend(docs.into_values());
    Ok(p)
}

/// The pages of a recipe that reads images only.
pub fn images_only(images: &[String]) -> Paired {
    let mut p = Paired::default();
    let pages = by_image(images, &mut p.warnings);
    p.pages = pages
        .into_iter()
        .map(|(id, n)| (id, Some(n), None))
        .collect();
    p
}

/// The pages of a recipe that reads page documents only.
pub fn documents_only(partners: &[String]) -> Paired {
    let mut p = Paired::default();
    let pages = by_document(partners, true, &mut p.warnings);
    p.pages = pages
        .into_iter()
        .map(|(id, n)| (id, None, Some(n)))
        .collect();
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn partner(p: &Paired) -> Option<&str> {
        p.pages.first()?.2.as_deref()
    }

    #[test]
    fn the_four_suffixes_count_in_their_order() {
        let mut names = v(&["p1.page.xml", "p1.alto.xml", "p1.tsdo.cbor", "p1.tsdo.json"]);
        while let Some(best) = names.last().cloned() {
            let p = pair(&v(&["p1.jpg"]), &names, false).unwrap();
            assert_eq!(partner(&p), Some(best.as_str()));
            // one page and one warning that names the others
            assert_eq!(p.pages.len(), 1);
            assert_eq!(p.warnings.len(), usize::from(names.len() > 1));
            assert!(
                names[..names.len() - 1]
                    .iter()
                    .all(|n| p.warnings[0].contains(n))
            );
            names.pop();
        }
    }

    #[test]
    fn plain_names_count_only_where_the_user_said_so() {
        for n in ["p1.json", "p1.cbor"] {
            let beside = pair(&v(&["p1.jpg"]), &v(&[n]), false).unwrap();
            assert_eq!((beside.pages.len(), beside.unpaired), (0, v(&["p1.jpg"])));
            assert_eq!(
                partner(&pair(&v(&["p1.jpg"]), &v(&[n]), true).unwrap()),
                Some(n)
            );
        }
        // a full suffix is still better, and still cut whole
        let p = pair(&v(&["p1.jpg"]), &v(&["p1.json", "p1.page.xml"]), true).unwrap();
        assert_eq!(partner(&p), Some("p1.page.xml"));
    }

    #[test]
    fn what_has_no_partner_is_named_from_both_sides() {
        let p = pair(
            &v(&["a.jpg", "página-ñ.png", "z.jpg"]),
            &v(&["b.tsdo.json", "página-ñ.tsdo.json", "z.tsdo.cbor"]),
            false,
        )
        .unwrap();
        let ids: Vec<_> = p.pages.iter().map(|p| p.0.as_str()).collect();
        assert_eq!(ids, ["página-ñ", "z"]);
        assert_eq!(p.unpaired, v(&["a.jpg", "b.tsdo.json"]));
        assert!(p.warnings.is_empty());
    }

    #[test]
    fn case_of_the_suffix_and_storage_of_accents_do_not_matter() {
        let (one, two) = ("\u{e1}.jpg", "a\u{301}.jpg");
        let p = pair(&v(&[one]), &v(&["a\u{301}.Alto.XML"]), false).unwrap();
        assert_eq!(p.pages[0].0, "\u{e1}");
        assert_eq!(partner(&p), Some("a\u{301}.Alto.XML"));
        let e = pair(&v(&[one, two]), &[], false).unwrap_err();
        assert!(e.contains(one) && e.contains(two), "{e}");
        // the case of the page's own name does
        assert_eq!(
            pair(&v(&["P1.jpg"]), &v(&["p1.json"]), true)
                .unwrap()
                .unpaired
                .len(),
            2
        );
        assert_eq!(same_file_key("\u{c1}.JSON"), same_file_key("a\u{301}.json"));
        // shorter than a suffix, and cut inside a letter
        assert_eq!(document("ñ", true), None);
        assert_eq!(document("ñalto.xml", true), None);
    }

    #[test]
    fn a_runs_own_files_are_no_documents() {
        let own = v(&["summary.json", "x.lines.jsonl", ".json", "notes.txt"]);
        assert_eq!(
            pair(&v(&["summary.jpg", "x.jpg"]), &own, true).unwrap(),
            Paired {
                unpaired: v(&["summary.jpg", "x.jpg"]),
                ..Default::default()
            }
        );
        assert!(documents_only(&own).pages.is_empty());
    }

    #[test]
    fn two_images_of_one_page_give_one_page_and_a_warning() {
        let p = pair(&v(&["a.jpg", "a.png"]), &v(&["a.tsdo.json"]), false).unwrap();
        assert_eq!((p.pages.len(), p.warnings.len()), (1, 1));
        assert_eq!(p.pages[0].1.as_deref(), Some("a.jpg"));
        assert!(p.unpaired.is_empty());
        assert_eq!(images_only(&v(&["a.jpg", "a.png"])).pages.len(), 1);
    }
}
