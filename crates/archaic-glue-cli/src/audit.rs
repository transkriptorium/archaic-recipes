//! Looks for macros that could write unsafe code around what a function gives them. The compiler refuses unsafe code in a function, and says nothing when a
//! macro of another crate has written it, so a crate with such a macro is not offered. This is the second net: the walls around the compiler hold without it.
//!
//! It reads the crates a function can name, those that are offered, and every crate one of these hands on (`pub use`, `pub extern crate`, or another name
//! given by `use ... as`), and so on. What it does not see: macros of std, which come with the compiler; what a procedural macro puts together from text or
//! names and not in `quote!`; and macros made by other macros.
use proc_macro2::{TokenStream, TokenTree};
use serde_json::Value as Json;
use std::collections::BTreeSet;
use std::path::Path;

/// A macro anybody can call, and what is in it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub krate: String,
    /// Its name, or the file of a procedural one.
    pub at: String,
    pub what: String,
}

/// Macros that were read and are harmless, with the reason.
const READ: &[(&str, &str, &str)] = &[(
    "tokio",
    "pin",
    "puts what it is given into `Pin::new_unchecked` and nothing else; not offered now",
)];

pub fn allowed(f: &Finding) -> bool {
    READ.iter().any(|(k, at, _)| *k == f.krate && *at == f.at)
}

const WORDS: [&str; 8] = [
    "unsafe",
    "asm",
    "global_asm",
    "naked_asm",
    "llvm_asm",
    "extern",
    "link_section",
    "no_mangle",
];

fn is(t: Option<&TokenTree>, c: char) -> bool {
    matches!(t, Some(TokenTree::Punct(p)) if p.as_char() == c)
}

fn word(t: Option<&TokenTree>) -> String {
    match t {
        Some(TokenTree::Ident(i)) => i.to_string(),
        _ => String::new(),
    }
}

/// What in these tokens could write unsafe code, or call a macro that the caller names.
fn suspicious(tokens: TokenStream, out: &mut Vec<String>) {
    let all: Vec<_> = tokens.into_iter().collect();
    for (i, t) in all.iter().enumerate() {
        match t {
            TokenTree::Ident(_) => {
                let w = word(Some(t));
                // `$crate::...` and `extern crate` write no code of the caller's
                if WORDS.contains(&w.as_str()) && word(all.get(i + 1)) != "crate" {
                    out.push(w.clone());
                }
                let given = i > 0 && is(all.get(i - 1), '$') && w != "crate";
                if given && is(all.get(i + 1), '!') && !is(all.get(i + 2), '=') {
                    out.push(format!("${w}!"));
                }
            }
            TokenTree::Group(g) => {
                // `#[link(...)]`, `#![crate_type = ...]`
                let hash = is(all.get(i.wrapping_sub(1)), '#')
                    || is(all.get(i.wrapping_sub(1)), '!') && is(all.get(i.wrapping_sub(2)), '#');
                if let Some(a) = hash
                    .then(|| crate::check::not_its_own(g.stream()))
                    .flatten()
                {
                    out.push(a.into());
                }
                // `$($path)::*!(...)`
                let mut after = i + 1;
                while is(all.get(after), ':') || is(all.get(after), '*') || is(all.get(after), '+')
                {
                    after += 1;
                }
                if i > 0 && is(all.get(i - 1), '$') && after > i + 1 && is(all.get(after), '!') {
                    out.push("$(...)!".into());
                }
                suspicious(g.stream(), out);
            }
            _ => {}
        }
    }
}

/// The macros of one file. `procedural`: of a crate of procedural macros, where the code is in `quote!` and its like.
fn file(tokens: TokenStream, procedural: bool, found: &mut impl FnMut(String, String)) {
    let all: Vec<_> = tokens.into_iter().collect();
    let mut exported = false;
    for (i, t) in all.iter().enumerate() {
        if let TokenTree::Group(g) = t {
            let text = g.stream().to_string();
            if i > 0 && is(all.get(i - 1), '#') {
                exported |= text.contains("macro_export");
                continue;
            }
            let bang = i > 1 && is(all.get(i - 1), '!');
            let made = if bang {
                word(all.get(i - 2))
            } else {
                String::new()
            };
            if procedural && made.contains("quote") {
                let mut out = vec![];
                suspicious(g.stream(), &mut out);
                out.into_iter().for_each(|w| found("quote!".into(), w));
            }
            // `macro_rules! name { ... }`
            let rules = i > 2 && is(all.get(i - 2), '!') && word(all.get(i - 3)) == "macro_rules";
            if rules {
                if exported {
                    let mut out = vec![];
                    suspicious(g.stream(), &mut out);
                    let name = word(all.get(i - 1));
                    out.into_iter().for_each(|w| found(name.clone(), w));
                }
                exported = false;
                continue;
            }
            file(g.stream(), procedural, found);
        } else if is(Some(t), ';') {
            exported = false;
        }
    }
}

/// The text of each Rust file of the crate in `dir`, by its path in it.
fn sources(dir: &Path) -> Result<Vec<(String, TokenStream)>, String> {
    let (mut out, mut folders) = (vec![], vec![dir.join("src")]);
    while let Some(d) = folders.pop() {
        let of = |e: std::io::Error| format!("{}: {e}", d.display());
        for e in std::fs::read_dir(&d).map_err(of)? {
            let path = e.map_err(of)?.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|x| x == "rs") {
                let text = std::fs::read_to_string(&path).map_err(of)?;
                let tokens = text.parse();
                let tokens = tokens.map_err(|e| format!("{}: {e}", path.display()))?;
                let name = path.strip_prefix(dir).unwrap_or(&path);
                out.push((name.display().to_string(), tokens));
            }
        }
    }
    Ok(out)
}

/// The names in the statements that hand something on: `pub use a::b;`, `pub extern crate a;`, `use a as b;`.
fn named(tokens: TokenStream, out: &mut BTreeSet<String>) {
    let all: Vec<_> = tokens.into_iter().collect();
    for (i, t) in all.iter().enumerate() {
        if let TokenTree::Group(g) = t {
            named(g.stream(), out);
        }
        if word(Some(t)) != "use" && !(word(Some(t)) == "extern" && word(all.get(i + 1)) == "crate")
        {
            continue;
        }
        // `pub use` and `pub(...) use`
        let before = |n: usize| i.checked_sub(n).map_or(String::new(), |j| word(all.get(j)));
        let public = before(1) == "pub" || before(2) == "pub";
        let end = all[i..].iter().position(|t| is(Some(t), ';')).unwrap_or(0);
        let words = words(all[i..i + end].iter().cloned().collect());
        if public || words.iter().any(|w| w == "as") {
            out.extend(words);
        }
    }
}

fn words(tokens: TokenStream) -> Vec<String> {
    let of = |t: TokenTree| match t {
        TokenTree::Ident(i) => vec![i.to_string().trim_start_matches("r#").to_string()],
        TokenTree::Group(g) => words(g.stream()),
        _ => vec![],
    };
    tokens.into_iter().flat_map(of).collect()
}

/// Every macro of the crate in `dir` that others can call and that has something in it that a person must read.
pub fn macros(krate: &str, dir: &Path, procedural: bool) -> Result<Vec<Finding>, String> {
    let mut out = BTreeSet::new();
    for (name, tokens) in sources(dir)? {
        file(tokens, procedural, &mut |at, what| {
            let at = if at == "quote!" { name.clone() } else { at };
            let krate = krate.into();
            out.insert(Finding { krate, at, what });
        });
    }
    Ok(out.into_iter().collect())
}

/// What a procedural macro does by itself when it is called, inside the compiler: files, programs, connections and the environment. The walls hold it in the
/// function's own folder; whoever offers it should know. Of the crates it uses itself, and of what it reaches by another name, this says nothing.
fn deeds(tokens: TokenStream) -> BTreeSet<&'static str> {
    const DEEDS: [&str; 4] = ["env", "fs", "net", "process"];
    let all: Vec<_> = tokens.into_iter().collect();
    let mut out = BTreeSet::new();
    for (i, t) in all.iter().enumerate() {
        match t {
            TokenTree::Group(g) => out.extend(deeds(g.stream())),
            TokenTree::Ident(_) => {
                let w = word(Some(t));
                // `std::fs`, `fs::read`, `use std::{fs, ...}`
                let both = |a, b| is(all.get(a), ':') && is(all.get(b), ':');
                let path = both(i + 1, i + 2) || i > 1 && both(i - 1, i - 2);
                let listed = is(all.get(i + 1), ',') || i > 0 && is(all.get(i - 1), ',');
                let known = DEEDS.into_iter().find(|d| *d == w);
                out.extend(known.filter(|_| path || listed));
            }
            _ => {}
        }
    }
    out
}

/// The procedural macros among the crates of `metadata`, with what each does.
pub fn procedural(metadata: &Json) -> Result<Vec<String>, String> {
    let mut out = vec![];
    for p in metadata["packages"].as_array().into_iter().flatten() {
        let targets = p["targets"].as_array().into_iter().flatten();
        let dir = p["manifest_path"]
            .as_str()
            .and_then(|m| Path::new(m).parent());
        let (true, Some(dir)) = (
            targets.into_iter().any(|t| t["kind"][0] == "proc-macro"),
            dir,
        ) else {
            continue;
        };
        let all = sources(dir)?.into_iter().flat_map(|(_, t)| deeds(t));
        let all: BTreeSet<_> = all.collect();
        if !all.is_empty() {
            let all: Vec<_> = all.into_iter().collect();
            out.push(format!(
                "{} uses std::{}",
                p["name"].as_str().unwrap_or_default(),
                all.join(", std::")
            ));
        }
    }
    Ok(out)
}

/// Reads all that a function of the package `offered` could call, by what `cargo metadata` says.
pub fn reachable(metadata: &Json, offered: &str) -> Result<Vec<Finding>, String> {
    let list = |v: &Json| v.as_array().cloned().unwrap_or_default();
    let packages = list(&metadata["packages"]);
    let nodes = list(&metadata["resolve"]["nodes"]);
    let package = |id: &Json| packages.iter().find(|p| p["id"] == *id);
    let start = packages.iter().find(|p| p["name"] == offered);
    let start = start.ok_or("audit: nothing is offered")?;
    let (mut found, mut seen) = (vec![], BTreeSet::new());
    let mut next = vec![(start["id"].clone(), true)];
    while let Some((id, first)) = next.pop() {
        let p = package(&id).ok_or("audit: a package without an entry")?;
        let dir = p["manifest_path"]
            .as_str()
            .and_then(|m| Path::new(m).parent());
        let dir = dir.ok_or("audit: a package without a folder")?;
        let mut on = BTreeSet::new();
        if !first {
            let procedural = list(&p["targets"])
                .iter()
                .any(|t| t["kind"][0] == "proc-macro");
            found.extend(macros(
                p["name"].as_str().unwrap_or_default(),
                dir,
                procedural,
            )?);
            // such a crate can hand on its own macros and nothing else
            if !procedural {
                for (_, tokens) in sources(dir)? {
                    named(tokens, &mut on);
                }
            }
        }
        let node = nodes.iter().find(|n| n["id"] == id);
        for d in list(&node.ok_or("audit: a package without its dependencies")?["deps"]) {
            // the name it has in this crate
            let name = d["name"].as_str().unwrap_or_default();
            if (first || on.contains(name)) && seen.insert(d["pkg"].to_string()) {
                next.push((d["pkg"].clone(), false));
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(code: &str, procedural: bool) -> Vec<String> {
        let mut out = vec![];
        file(code.parse().unwrap(), procedural, &mut |at, what| {
            out.push(format!("{at}: {what}"))
        });
        out
    }

    #[test]
    fn a_macro_that_writes_for_its_caller_is_found() {
        let export = |body: &str| {
            format!("mod a {{ #[macro_export] #[doc(hidden)] macro_rules! m {{ {body} }} }}")
        };
        for (body, what) in [
            ("($e:expr) => { unsafe { $e } };", "m: unsafe"),
            (
                "($($t:tt)*) => { core::arch::global_asm!($($t)*); };",
                "m: global_asm",
            ),
            ("($i:path, $($t:tt)*) => { $i!($($t)*); };", "m: $i!"),
            ("($($p:ident)::* $t:tt) => { $($p)::*! $t };", "m: $(...)!"),
            ("($t:item) => { unsafe extern \"C\" { $t } };", "m: unsafe"),
            (
                "($n:tt) => { #[link(name = $n)] extern \"C\" {} };",
                "m: link",
            ),
            (
                "($p:tt) => { #[cfg_attr(all(), path = $p)] mod x; };",
                "m: path",
            ),
            (
                "() => {}; ($a:tt) => { #[link_section = $a] static X: u8 = 1; };",
                "m: link_section",
            ),
        ] {
            assert_eq!(
                found(&export(body), false).first().map(String::as_str),
                Some(what),
                "{body}"
            );
        }
        for body in [
            "($a:expr) => { $crate::f($a) };",
            "($a:ident) => { if $a != 1 { println!(\"{}\", $a) } };",
        ] {
            assert_eq!(found(&export(body), false), Vec::<String>::new(), "{body}");
        }
        // not for others
        assert_eq!(
            found("macro_rules! m { ($e:expr) => { unsafe { $e } } }", false),
            Vec::<String>::new()
        );
        assert_eq!(
            found("fn f() { quote! { unsafe { #x } } }", true),
            ["quote!: unsafe"]
        );
        assert_eq!(
            found("fn f() { unsafe { g() } }", true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn what_a_procedural_macro_does_by_itself_is_named() {
        let of = |code: &str| deeds(code.parse().unwrap()).into_iter().collect::<Vec<_>>();
        assert_eq!(of("fn f() { std::fs::read(p) }"), ["fs"]);
        assert_eq!(
            of("use std::{env, fs as files}; fn f() { a::process::Command::new(x) }"),
            ["env", "fs", "process"]
        );
        assert_eq!(of("use std::net; use std::{fs, io};"), ["fs", "net"]);
        assert_eq!(
            of("fn f(env: u8) { let process = env; quote! { net } }"),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn what_a_crate_hands_on_is_known() {
        let on = |code: &str| {
            let mut out = BTreeSet::new();
            named(code.parse().unwrap(), &mut out);
            out.contains("dep")
        };
        for code in [
            "pub use dep;",
            "mod p { pub use {a, dep}; }",
            "pub use ::dep::x::y;",
            "pub extern crate dep;",
            "use dep as other; pub use other::m;",
            "pub(crate) use dep;",
        ] {
            assert!(on(code), "{code}");
        }
        assert!(!on("use dep::m; pub fn f() { dep::m!() }"));
    }
}
