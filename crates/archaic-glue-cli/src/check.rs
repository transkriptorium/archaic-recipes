//! What a glue crate may be. The rules are a list of what is allowed: a key nobody thought of is refused.
use crate::problem::Wrong;
use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use std::collections::BTreeSet;
use std::path::Path;
use toml::{Table, Value};

/// A crate that keeps the rules.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    /// The function, `reading_vote`.
    pub name: String,
    pub version: String,
    /// `glue-reading-vote`.
    pub krate: String,
    pub dependencies: BTreeSet<String>,
}

/// The images of the builder and the publisher are called `glue-builder` and `glue-publisher`.
const TAKEN: [&str; 2] = ["builder", "publisher"];

/// The reader of the macro that compiles it, so that both say the same.
#[path = "../../archaic-glue-macros/src/schema.rs"]
#[allow(dead_code)]
mod schema;

pub fn good_name(n: &str) -> bool {
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    n.starts_with(|c: char| c.is_ascii_lowercase())
        && n.chars().all(ok)
        && n.len() <= 48
        && !TAKEN.contains(&n)
}

pub fn good_version(v: &str) -> bool {
    let part = |p: &str| {
        let digits = !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit());
        digits && (p == "0" || !p.starts_with('0'))
    };
    v.split('.').count() == 3 && v.split('.').all(part)
}

const PACKAGE: [&str; 8] = [
    "name",
    "version",
    "edition",
    "rust-version",
    "publish",
    "description",
    "license",
    "repository",
];

fn dependency(name: &str, v: &Value, offered: Option<&BTreeSet<String>>) -> Result<(), Wrong> {
    let wrong = |code, more: &[_], e: String| {
        Err(Wrong::new(
            code,
            TOML,
            &[&[("dependency", name)], more].concat(),
            e,
        ))
    };
    let none = Table::new();
    let t = v.as_table().unwrap_or(&none);
    if t.get("workspace") != Some(&Value::Boolean(true)) {
        return wrong(
            "dependency_not_workspace",
            &[],
            format!(
                "dependency `{name}`: write `{name}.workspace = true`, its version is that of the workspace"
            ),
        );
    }
    let known = ["workspace", "features", "default-features"];
    if let Some(k) = t.keys().find(|k| !known.contains(&k.as_str())) {
        return wrong(
            "dependency_not_workspace",
            &[],
            format!("dependency `{name}`: `{k}` is not allowed"),
        );
    }
    match offered {
        Some(all) if !all.contains(name) => {
            let all: Vec<_> = all.iter().map(String::as_str).collect();
            let all = all.join(", ");
            let e = format!("dependency `{name}` is not offered here; there are {all}");
            wrong("dependency_not_offered", &[("offered", &all)], e)
        }
        _ => Ok(()),
    }
}

/// The longest name of a service in archaic-deploy.
const SERVICE_MAX: usize = 58;
const TOML: &str = "Cargo.toml";
const LIB: &str = "src/lib.rs";
const SCHEMA: &str = "params.schema.json";

fn toml(code: &'static str, values: &[(&'static str, &str)], e: String) -> Wrong {
    Wrong::new(code, TOML, values, format!("{TOML}: {e}"))
}

fn not_allowed(key: &str, what: String) -> Wrong {
    toml("manifest_not_allowed", &[("key", key)], what)
}

/// Checks the crate in `dir`. `offered`: the only dependencies it may have; for code that comes from a website.
pub fn check(dir: &Path, offered: Option<&BTreeSet<String>>) -> Result<Checked, Wrong> {
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).map_err(|e| Wrong::unreadable(f, e));
    let manifest: Table = read(TOML)?
        .parse()
        .map_err(|e: toml::de::Error| Wrong::unreadable(TOML, e.message()))?;
    if dir.join("build.rs").exists() {
        let e = "build.rs: a glue function has no build script";
        return Err(Wrong::new(
            "file_not_allowed",
            "",
            &[("file", "build.rs")],
            e,
        ));
    }
    let allowed = ["package", "dependencies", "dev-dependencies", "lints"];
    if let Some(k) = manifest.keys().find(|k| !allowed.contains(&k.as_str())) {
        let k = format!("[{k}]");
        return Err(not_allowed(&k, format!("`{k}` is not allowed")));
    }
    // unsafe code could do what no list of the compiler names: the assembler opens files by itself, and a section can hold code that runs before `main`.
    // Here and not only in our build, so that it holds wherever the crate is compiled and is in its fingerprint
    let forbids = "[lints.rust]\nunsafe_code = \"forbid\"\n".parse::<Table>();
    if manifest.get("lints") != forbids.expect("ours").get("lints") {
        let e = "it needs [lints.rust] with unsafe_code = \"forbid\", and no other lints";
        return Err(toml("lints_missing", &[], e.into()));
    }
    let table = |k: &str| manifest.get(k).and_then(Value::as_table);
    let package = table("package").ok_or_else(|| Wrong::unreadable(TOML, "no [package]"))?;
    if let Some(k) = package.keys().find(|k| !PACKAGE.contains(&k.as_str())) {
        return Err(not_allowed(k, format!("`{k}` in [package] is not allowed")));
    }
    let text = |k: &str| package.get(k).and_then(Value::as_str);
    let krate = text("name").ok_or_else(|| Wrong::unreadable(TOML, "no name"))?;
    let kebab = krate.strip_prefix("glue-").unwrap_or_default();
    let name = kebab.replace('-', "_");
    if TAKEN.contains(&kebab) {
        let e = format!("no function can be called `{kebab}`: the image of the {kebab} is");
        return Err(toml("name_reserved", &[("name", kebab)], e));
    }
    if !good_name(&name) || kebab.contains('_') {
        let e = format!("`{krate}`: the crate of the function `read_it` is called `glue-read-it`");
        return Err(toml(
            "name_wrong",
            &[("name", krate), ("expected", "glue-read-it")],
            e,
        ));
    }
    let version = text("version").unwrap_or_default();
    if !good_version(version) {
        let e = format!("version `{version}` is not MAJOR.MINOR.PATCH, of its own");
        return Err(toml("version_wrong", &[("version", version)], e));
    }
    // the service of it is called `glue-read-it-0-1-0`, and the deployer puts `-0` behind that
    let service = "glue-".len() + kebab.len() + 1 + version.len();
    if service > SERVICE_MAX {
        let most = kebab.len() - (service - SERVICE_MAX);
        let e = format!(
            "`{name}` is too long: with the version {version} it may have {most} characters"
        );
        return Err(toml(
            "name_too_long",
            &[("name", &name), ("most", &most.to_string())],
            e,
        ));
    }
    // an older one takes blocks for the linker that need no word `unsafe`
    if text("edition") != Some("2024") {
        return Err(toml(
            "edition_wrong",
            &[],
            "it needs edition = \"2024\"".into(),
        ));
    }
    let mut dependencies = BTreeSet::new();
    for section in ["dependencies", "dev-dependencies"] {
        for (n, v) in table(section).into_iter().flatten() {
            dependency(n, v, offered)?;
            dependencies.insert(n.clone());
        }
    }
    schema::read(&read(SCHEMA)?).map_err(|e| {
        Wrong::new(
            "params_schema_wrong",
            SCHEMA,
            &[("why", &e)],
            format!("{SCHEMA}: {e}"),
        )
    })?;
    // what the function is must be whole in its files: no links, and nothing brought in from elsewhere
    archaic_glue::fingerprint(dir).map_err(|e| Wrong::unreadable("", e))?;

    let mut all = String::new();
    sources(dir, &dir.join("src"), &mut all)?;
    let found: Vec<_> = all.split("#[archaic_glue::function").skip(1).collect();
    let [one] = found[..] else {
        let n = found.len().to_string();
        let e = format!("src/ has {n} functions with #[archaic_glue::function], and must have one");
        return Err(Wrong::new("not_one_function", LIB, &[("found", &n)], e));
    };
    let head = one.split(")]").next().unwrap_or_default();
    if !head.contains(&format!("name = \"{name}\"")) {
        let theirs = head
            .split("name = \"")
            .nth(1)
            .and_then(|n| n.split('"').next());
        let values = [("name", theirs.unwrap_or_default()), ("expected", &name)];
        let e = format!("the function of `{krate}` must have name = \"{name}\"");
        return Err(Wrong::new("name_wrong", LIB, &values, e));
    }
    Ok(Checked {
        name,
        version: version.into(),
        krate: krate.into(),
        dependencies,
    })
}

/// Attributes that say what is compiled, from where, and what the linker gets.
const NOT_ITS_OWN: [&str; 4] = ["crate_name", "crate_type", "link", "path"];

/// One of these in what stands between the brackets of an attribute.
pub(crate) fn not_its_own(tokens: TokenStream) -> Option<&'static str> {
    tokens.into_iter().find_map(|t| match t {
        TokenTree::Ident(i) => {
            let i = i.to_string();
            let i = i.strip_prefix("r#").unwrap_or(&i);
            NOT_ITS_OWN.into_iter().find(|n| *n == i)
        }
        TokenTree::Group(g) => not_its_own(g.stream()),
        _ => None,
    })
}

/// One of these in the attributes of a source. A second net: what a macro puts together here is not seen, and the walls and the ban on unsafe code hold without it.
fn attribute(tokens: TokenStream) -> Option<&'static str> {
    let mut after_hash = false;
    for t in tokens {
        after_hash = match t {
            TokenTree::Group(g) if after_hash => match not_its_own(g.stream()) {
                None => false,
                found => return found,
            },
            TokenTree::Group(g) => match attribute(g.stream()) {
                None => false,
                found => return found,
            },
            TokenTree::Punct(p) => p.as_char() == '#' || after_hash && p.as_char() == '!',
            _ => false,
        };
    }
    None
}

/// Without what only the function's own tests have, which run in no host: the item behind `#[cfg(test)]` or `#[test]`.
fn without_tests(tokens: TokenStream) -> TokenStream {
    let (mut out, mut hash, mut skip) = (vec![], false, false);
    for t in tokens {
        let of_a_test = |g: &Group| {
            let what = g.stream().to_string().replace(' ', "");
            hash && ["cfg(test)", "test"].contains(&what.as_str())
        };
        match &t {
            TokenTree::Group(g) if of_a_test(g) => skip = true,
            // its body, or the end of an item without one
            TokenTree::Group(g) if skip && g.delimiter() == Delimiter::Brace => skip = false,
            TokenTree::Punct(p) if skip && p.as_char() == ';' => skip = false,
            _ if skip => {}
            TokenTree::Group(g) => {
                let inside = Group::new(g.delimiter(), without_tests(g.stream()));
                out.push(inside.into());
            }
            _ => out.push(t.clone()),
        }
        hash = matches!(&t, TokenTree::Punct(p) if p.as_char() == '#');
    }
    out.into_iter().collect()
}

/// A macro that prints. What a function prints goes to the log of its host, and it sees nothing but pages. A second net too: `std::io::stdout` is not seen here.
fn prints(tokens: TokenStream) -> Option<&'static str> {
    const PRINT: [&str; 5] = ["println", "print", "eprintln", "eprint", "dbg"];
    let mut named = None;
    let mut all = tokens.into_iter().peekable();
    while let Some(t) = all.next() {
        named = match t {
            // `print != 1` compares
            TokenTree::Punct(p) if p.as_char() == '!' && named.is_some() => match all.peek() {
                Some(TokenTree::Group(_)) => return named,
                _ => None,
            },
            TokenTree::Ident(i) => PRINT.into_iter().find(|p| i == p),
            TokenTree::Group(g) => match prints(g.stream()) {
                None => None,
                found => return found,
            },
            _ => None,
        };
    }
    None
}

/// What of a call would still be there in the next one, or after its end, when the function is linked into a host: a `static` that can change, which could carry one
/// client's page into another's, and a thread that nobody waits for. A second net too: another name for the type is not seen here.
fn stays(tokens: TokenStream, ours: bool) -> Option<String> {
    const CHANGE: [&str; 6] = ["Mutex", "RwLock", "Cell", "RefCell", "OnceCell", "OnceLock"];
    // `ours`: `Cell` is that of a table
    let changes = |t: &str| {
        let cell = |w: &str| {
            w == "Cell" && (ours || t.contains("archaic_ports::Cell")) && !t.contains("cell::Cell")
        };
        let mut words = t.split(|c: char| !c.is_alphanumeric());
        words.any(|w| CHANGE.contains(&w) && !cell(w) || w.starts_with("Atomic"))
    };
    let all: Vec<_> = tokens.into_iter().collect();
    for (n, t) in all.iter().enumerate() {
        let before = |k: usize| {
            n.checked_sub(k)
                .map(|n| all[n].to_string())
                .unwrap_or_default()
        };
        let of_thread = || before(1) == ":" && before(3) == "thread";
        match t {
            TokenTree::Group(g) => {
                if let Some(found) = stays(g.stream(), ours) {
                    return Some(found);
                }
                // `thread::{spawn}`
                let words = g.stream().to_string();
                let mut words = words.split([' ', ',']);
                if let Some(w) = words
                    .find(|w| ["spawn", "Builder"].contains(w))
                    .filter(|_| of_thread())
                {
                    return Some(format!("thread::{w}"));
                }
            }
            TokenTree::Ident(i) if (i == "spawn" || i == "Builder") && of_thread() => {
                return Some(format!("thread::{i}"));
            }
            // and not the lifetime
            TokenTree::Ident(i) if i == "static" && before(1) != "'" => {
                let item = all[n + 1..].iter().map(ToString::to_string);
                let ty: Vec<_> = item.take_while(|t| t != "=" && t != ";").collect();
                if changes(&ty.concat()) {
                    return Some(format!("static {}", ty[0]));
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether a file calls the cell of a table `Cell`, and not the one of the standard library that can change.
fn has_our_cell(tokens: &TokenStream) -> bool {
    let text = tokens.to_string().replace(' ', "");
    let mut lists = text.split("archaic_ports::").skip(1);
    lists.any(|l| match l.strip_prefix('{') {
        Some(l) => l
            .split('}')
            .next()
            .unwrap_or_default()
            .split(',')
            .any(|n| n == "Cell"),
        None => l.starts_with("Cell") || l.starts_with('*'),
    })
}

fn sources(root: &Path, dir: &Path, out: &mut String) -> Result<(), Wrong> {
    let named = |p: &Path| p.strip_prefix(root).unwrap_or(p).display().to_string();
    let of = |p: &Path, e: std::io::Error| Wrong::unreadable(&named(p), e);
    for e in std::fs::read_dir(dir).map_err(|e| of(dir, e))? {
        let path = e.map_err(|e| of(dir, e))?.path();
        if path.is_dir() {
            sources(root, &path, out)?;
        } else if path.extension().is_some_and(|x| x == "rs") {
            let text = std::fs::read_to_string(&path).map_err(|e| of(&path, e))?;
            // what is no Rust is for the compiler to say, with its place
            let tokens: Option<TokenStream> = text.parse().ok();
            let own = tokens.clone().map(without_tests);
            if let Some(m) = own.clone().and_then(prints) {
                let file = named(&path);
                let e = format!(
                    "{file}: a function may not print (`{m}!`): it would be in a log, and a page's words belong in none"
                );
                return Err(Wrong::new("print_not_allowed", &file, &[("macro", m)], e));
            }
            let ours = tokens.as_ref().is_some_and(has_our_cell);
            if let Some(what) = own.and_then(|t| stays(t, ours)) {
                let file = named(&path);
                let e = format!(
                    "{file}: nothing of a call may stay when it is over (`{what}`): the next one can be another client's page. For something fixed use a `LazyLock`"
                );
                return Err(Wrong::new(
                    "state_not_allowed",
                    &file,
                    &[("what", &what)],
                    e,
                ));
            }
            if let Some(a) = tokens.and_then(attribute) {
                let file = named(&path);
                let e = format!("{file}: a function may not have the attribute `{a}`");
                return Err(Wrong::new(
                    "attribute_not_allowed",
                    &file,
                    &[("attribute", a)],
                    e,
                ));
            }
            out.push_str(&text);
        }
    }
    Ok(())
}
