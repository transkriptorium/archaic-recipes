//! Tracked text files must not name private paths, hosts or the assistant. Fixtures (recorded data, public pages) and the changelog
//! history are not scanned.
use std::process::Command;

const BANNED: [&str; 8] = [
    "/home/",
    "/DATA/",
    "gulden",
    "rustico",
    "storage1",
    "storage2",
    "Claude",
    "Anthropic",
];
/// Names of private recipes, transforms and hosts, stored reversed so this file does not spell them out.
const BANNED_REVERSED: [&str; 17] = [
    "tneciv",
    "redaeRtsaP",
    "newQ",
    "egrem_otla",
    "egrem.otla",
    "senil_daer",
    "xif_tuoyal",
    "kramretaw",
    "scod-detnirp",
    "kcap-epicer",
    "kcap_epicer",
    "ia.muirotpirksnart",
    "nehpyh",
    "esilanif",
    "deppihs_erapmoc",
    "derohtuA-oC",
    "sr-st",
];

#[test]
fn tracked_text_files_name_nothing_private() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = Command::new("git")
        .current_dir(&root)
        .args(["ls-files", "-z"])
        .output();
    let Some(out) = out.ok().filter(|o| o.status.success()) else {
        eprintln!("SKIPPED hygiene: not a git checkout");
        return;
    };
    let mut hits = vec![];
    for f in String::from_utf8(out.stdout)
        .unwrap()
        .split('\0')
        .filter(|f| !f.is_empty())
    {
        if f.starts_with("fixtures/")
            || f == "CHANGELOG.md"
            || f == "Cargo.lock"
            || f.ends_with("hygiene.rs")
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(f)) else {
            continue;
        }; // binary or missing
        for (n, line) in text.lines().enumerate() {
            let rev: Vec<String> = BANNED_REVERSED
                .iter()
                .map(|w| w.chars().rev().collect())
                .collect();
            if let Some(w) = BANNED
                .iter()
                .copied()
                .chain(rev.iter().map(String::as_str))
                .find(|w| line.contains(*w))
            {
                hits.push(format!("{f}:{}: {w}", n + 1));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "private names in tracked files:\n{}",
        hits.join("\n")
    );
}

/// The engine carries a host's page documents without knowing their library, so it never depends on it.
#[test]
fn the_lock_file_has_no_page_document_library() {
    let lock = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock");
    let name: String = "sr-st".chars().rev().collect();
    let lock = std::fs::read_to_string(lock).unwrap();
    assert!(!lock.contains(&format!("name = \"{name}\"")));
}
