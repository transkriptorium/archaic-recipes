//! One call, bytes in and bytes out: the same path in the host's process and in a service, so that moving a function changes no output.
use crate::{GlueError, Params, json, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Once;
use std::sync::atomic::{AtomicUsize, Ordering};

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

/// The calls that run now, on any thread.
static RUNNING: AtomicUsize = AtomicUsize::new(0);

struct Runs;

impl Drop for Runs {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs `f` and gives the text of its panic. That text can quote a page, so while a function runs the log of the program gets only the place of a panic, on
/// every thread: one that the function started is not known from one of the host.
fn quiet<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if RUNNING.load(Ordering::SeqCst) == 0 {
                return before(info);
            }
            let at = info.location().map_or(String::new(), |l| format!(" at {l}"));
            eprintln!("panicked{at}, while a glue function ran: its text is not shown, it can quote a page");
        }));
    });
    RUNNING.fetch_add(1, Ordering::SeqCst);
    let _runs = Runs;
    catch_unwind(AssertUnwindSafe(f)).map_err(|p| {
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
