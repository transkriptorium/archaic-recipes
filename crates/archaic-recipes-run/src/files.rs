//! File names for a page's items: safe on every file system, fixed before the first write, never two alike.
use crate::items::Item;
use std::collections::{HashMap, HashSet};

/// Longest name before its extension, in bytes.
const MAX: usize = 180;

/// `s` as one file or folder name: letters and digits of any script, `-`, `_` and `.` stay, every other character becomes `%XX` per UTF-8 byte, and a
/// leading `.` becomes `%2E`. A name over 180 bytes ends in `~` and a hash of the whole, so long names that begin alike stay apart. An empty one is `_`.
pub fn safe_name(s: &str) -> String {
    fit(s, MAX)
}

fn fit(s: &str, max: usize) -> String {
    let pieces = s.char_indices().map(|(at, c)| {
        if c.is_alphanumeric() || matches!(c, '-' | '_') || (c == '.' && at > 0) {
            return c.to_string();
        }
        let mut utf8 = [0; 4];
        let utf8 = c.encode_utf8(&mut utf8).bytes();
        utf8.map(|b| format!("%{b:02X}")).collect()
    });
    let mut out = String::new();
    // where to cut if it gets too long: after a whole piece, with room for `~` and the hash
    let mut cut = 0;
    for p in pieces {
        out += &p;
        if out.len() + 17 <= max {
            cut = out.len();
        }
    }
    if out.is_empty() {
        return "_".into();
    }
    if out.len() > max {
        // FNV-1a: the same name in every run and every release
        let hash = s.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        out.truncate(cut);
        out += &format!("~{hash:016x}");
    }
    out
}

/// A file name for each item, in list order. Of names that are alike without case, the second gets `~2`, the third `~3`; `~` never comes from an id.
pub fn file_names(items: &[Item], ext: &str) -> Vec<String> {
    let mut taken = HashSet::new();
    let mut alike: HashMap<String, usize> = HashMap::new();
    items
        .iter()
        .map(|i| {
            let own = safe_name(&i.id);
            let n = alike.entry(own.to_lowercase()).or_insert(0);
            let name = loop {
                *n += 1;
                let name = if *n == 1 {
                    own.clone()
                } else {
                    let tail = format!("~{n}");
                    fit(&i.id, MAX - tail.len()) + &tail
                };
                if taken.insert(name.to_lowercase()) {
                    break name;
                }
            };
            format!("{name}.{ext}")
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(ids: &[&str]) -> Vec<String> {
        let items: Vec<Item> = ids
            .iter()
            .map(|id| Item {
                id: id.to_string(),
                fields: Default::default(),
            })
            .collect();
        file_names(&items, "png")
    }

    #[test]
    fn a_safe_name_is_one_name_and_says_what_it_came_from() {
        for (s, want) in [
            ("../x", "%2E.%2Fx"),
            ("..", "%2E."),
            ("a/b", "a%2Fb"),
            ("100%", "100%25"),
            ("línea-ñ", "línea-ñ"),
            ("a b~", "a%20b%7E"),
            ("", "_"),
        ] {
            assert_eq!(safe_name(s), want);
        }
    }

    #[test]
    fn a_long_name_is_cut_and_stays_apart_from_its_neighbour() {
        let long = "x".repeat(300);
        assert_eq!(safe_name(&long).len(), 180);
        assert_ne!(safe_name(&long), safe_name(&format!("{long}2")));
        assert_eq!(safe_name(&"x".repeat(180)), "x".repeat(180));
        // never cut inside a letter or an escape
        for s in ["ñ".repeat(200), "/".repeat(200)] {
            let n = safe_name(&s);
            assert!(n.len() <= 180);
            let (head, _) = n.split_once('~').unwrap();
            assert!(head.chars().all(|c| c == 'ñ') || head.replace("%2F", "").is_empty());
        }
    }

    #[test]
    fn alike_ids_get_a_number() {
        assert_eq!(
            names(&["a.b", "A.b", "a.b"]),
            ["a.b.png", "A.b~2.png", "a.b~3.png"]
        );
        // thousands of one id, long ones too, all differ and stay short
        let long = "x".repeat(300);
        let ids: Vec<&str> = (0..5000)
            .map(|i| if i % 2 == 0 { "a" } else { &long })
            .collect();
        let got = names(&ids);
        assert_eq!(got.iter().collect::<HashSet<_>>().len(), 5000);
        assert!(got.iter().all(|n| n.len() <= 180 + ".png".len()));
    }
}
