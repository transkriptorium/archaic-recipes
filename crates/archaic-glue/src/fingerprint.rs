use proc_macro2::{Delimiter, TokenStream, TokenTree};
use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;

fn no(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// The Rust files under `dir`, as `/`-separated paths from the crate's folder.
fn sources(dir: &Path, at: &str, out: &mut Vec<String>) -> io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().into_string();
        let name = name.map_err(|n| no(format!("{n:?} is not UTF-8")))?;
        let path = format!("{at}/{name}");
        if e.file_type()?.is_dir() {
            sources(&e.path(), &path, out)?;
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// What would bring something into the function that is in none of its files.
fn outside(tokens: TokenStream, in_attribute: bool) -> Option<String> {
    let all: Vec<_> = tokens.into_iter().collect();
    let is =
        |i: usize, c: char| matches!(all.get(i), Some(TokenTree::Punct(p)) if p.as_char() == c);
    all.iter().enumerate().find_map(|(i, t)| match t {
        TokenTree::Ident(id) => {
            let word = id.to_string();
            let word = word.trim_start_matches("r#");
            match word {
                "include" | "include_str" | "include_bytes" | "option_env" => {
                    Some(format!("{word}!"))
                }
                "env" if is(i + 1, '!') => Some("env!".into()),
                "path" if in_attribute && is(i + 1, '=') => Some("#[path]".into()),
                _ => None,
            }
        }
        TokenTree::Group(g) => {
            let attribute = g.delimiter() == Delimiter::Bracket
                && (is(i.wrapping_sub(1), '#')
                    || is(i.wrapping_sub(1), '!') && is(i.wrapping_sub(2), '#'));
            outside(g.stream(), in_attribute || attribute)
        }
        _ => None,
    })
}

/// What a function's crate in `dir` is, as `sha256:<hex>`: over its `Cargo.toml`, `params.schema.json` and `src/**/*.rs`. Two crates with the same name,
/// version and fingerprint are the same function, so a crate that takes code or text from anywhere else is an error. Line ends count as one, however
/// they are written.
pub fn fingerprint(dir: &Path) -> io::Result<String> {
    let mut files = vec!["Cargo.toml".to_string(), "params.schema.json".into()];
    sources(&dir.join("src"), "src", &mut files)?;
    files.sort();
    let mut h = Sha256::new();
    for f in files {
        let path = dir.join(&f);
        let of = |e: io::Error| io::Error::new(e.kind(), format!("{f}: {e}"));
        if std::fs::symlink_metadata(&path).map_err(of)?.is_symlink() {
            return Err(no(format!("{f} is a link: put the file itself there")));
        }
        let text = std::fs::read_to_string(&path).map_err(of)?;
        let text = text.replace("\r\n", "\n");
        if f.ends_with(".rs") {
            let tokens = text.parse::<TokenStream>();
            let tokens = tokens.map_err(|e| no(format!("{f}: it is not Rust: {e}")))?;
            if let Some(what) = outside(tokens, false) {
                return Err(no(format!(
                    "{f}: {what} brings in what is in none of the function's files"
                )));
            }
        }
        h.update(f.as_bytes());
        h.update([0]);
        h.update((text.len() as u64).to_le_bytes());
        h.update(text);
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("sha256:{hex}"))
}
