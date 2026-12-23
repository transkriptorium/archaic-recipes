//! One call, bytes in and bytes out: the same path in the host's process and in a service, so that moving a function changes no output.
use crate::{GlueError, Params, json, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Once;

/// `a.b[0].c` as serde_path_to_error counts it, as a JSON pointer.
fn pointer(path: &serde_path_to_error::Path) -> String {
    use serde_path_to_error::Segment as S;
    let one = |s: &S| match s {
        S::Seq { index } => format!("/{index}"),
        S::Map { key } => format!("/{}", key.replace('~', "~0").replace('/', "~1")),
        S::Enum { variant } => format!("/{variant}"),
        S::Unknown => "/?".into(),
    };
    let p: String = path.iter().map(one).collect();
    if p.is_empty() { "/".into() } else { p }
}

fn inputs<T: DeserializeOwned>(text: &[u8]) -> Result<T, GlueError> {
    let bad = |field: String, message: String| GlueError::Input { field, message };
    let v = json::read(text).map_err(|e| bad("/".into(), e))?;
    serde_path_to_error::deserialize(v).map_err(|e| bad(pointer(e.path()), e.inner().to_string()))
}

thread_local!(static INSIDE: Cell<bool> = const { Cell::new(false) });

/// Runs `f` and gives the text of its panic. That text can quote a page, so the log of the program gets only the place. Only on this thread: the host's others
/// keep theirs, and so do threads a function starts, which nothing tells from them.
fn quiet<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            match (INSIDE.get(), info.location()) {
                (true, Some(at)) => eprintln!("a glue function panicked at {at}"),
                (true, None) => eprintln!("a glue function panicked"),
                (false, _) => before(info),
            }
        }));
    });
    INSIDE.set(true);
    let r = catch_unwind(AssertUnwindSafe(f));
    INSIDE.set(false);
    r.map_err(|p| {
        let text = p.downcast_ref::<&str>().map(|s| s.to_string());
        let text = text.or_else(|| p.downcast_ref::<String>().cloned());
        text.unwrap_or_else(|| "without a text".into())
    })
}

pub fn call<I: DeserializeOwned, P: Params, O: Serialize>(
    text: &[u8],
    given: &[u8],
    f: impl FnOnce(I, &P) -> Result<O, GlueError>,
) -> Result<Vec<u8>, GlueError> {
    let given: P = params::read(given)?;
    let ins = inputs(text)?;
    // the same answer in both tiers, instead of a broken page here and a broken connection there
    let out = quiet(|| f(ins, &given));
    let out = out.map_err(|e| GlueError::failed(format!("the function panicked: {e}")))??;
    let out = serde_json::to_value(&out).map(json::sorted);
    let out = out.and_then(|v| serde_json::to_vec(&v));
    out.map_err(|e| GlueError::failed(format!("its output: {e}")))
}
