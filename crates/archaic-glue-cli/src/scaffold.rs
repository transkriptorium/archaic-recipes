//! `glue new` and `glue sync`: a new crate, and the list of crates the registry links.
use crate::check::good_name;
use std::path::Path;

const REGISTRY: &str = "crates/glue-registry/Cargo.toml";
const BEGIN: &str = "# glue:begin";
const END: &str = "# glue:end";

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Makes `glue/<kebab>/` with a function that works, and its line in the registry.
pub fn new(root: &Path, name: &str) -> Result<(), String> {
    if !good_name(name) {
        return Err(format!(
            "`{name}`: a name is a small letter and then small letters, digits and _, 48 in all"
        ));
    }
    let kebab = name.replace('_', "-");
    let dir = root.join("glue").join(&kebab);
    if dir.exists() {
        return Err(format!("{} is there already", dir.display()));
    }
    std::fs::create_dir_all(dir.join("src")).map_err(|e| format!("{}: {e}", dir.display()))?;
    let fill = |t: &str| t.replace("{name}", name).replace("{kebab}", &kebab);
    let files = [
        ("Cargo.toml", include_str!("../templates/Cargo.toml.txt")),
        (
            "params.schema.json",
            include_str!("../templates/params.schema.json"),
        ),
        ("src/lib.rs", include_str!("../templates/lib.rs")),
    ];
    for (f, text) in files {
        write(&dir.join(f), &fill(text))?;
    }
    sync(root)
}

/// The text of the registry's `Cargo.toml` with one dependency per crate between its two marks; all else stays as it is.
pub fn synced(manifest: &str, kebabs: &[String]) -> Result<String, String> {
    let missing = || format!("{REGISTRY} needs a line `{BEGIN}` and after it a line `{END}`");
    let start = manifest.find(BEGIN).ok_or_else(missing)?;
    let start = start + manifest[start..].find('\n').ok_or_else(missing)? + 1;
    let end = start + manifest[start..].find(END).ok_or_else(missing)?;
    let mut kebabs = kebabs.to_vec();
    kebabs.sort();
    let lines = kebabs
        .iter()
        .map(|k| format!("glue-{k} = {{ path = \"../../glue/{k}\" }}\n"));
    Ok([
        &manifest[..start],
        &lines.collect::<String>(),
        &manifest[end..],
    ]
    .concat())
}

pub fn sync(root: &Path) -> Result<(), String> {
    let path = root.join(REGISTRY);
    let manifest =
        std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let glue = root.join("glue");
    let dirs = std::fs::read_dir(&glue).map_err(|e| format!("{}: {e}", glue.display()))?;
    let dirs = dirs
        .flatten()
        .filter(|d| d.path().join("Cargo.toml").is_file());
    let kebabs: Vec<_> = dirs
        .filter_map(|d| d.file_name().into_string().ok())
        .collect();
    write(&path, &synced(&manifest, &kebabs)?)
}
