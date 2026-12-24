//! One call, bytes in and bytes out: the same path in the host's process and in a service, so that moving a function changes no output.
use crate::{GlueError, GlueFn, Params, json, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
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

/// The values of a call by name, each to be taken once.
pub struct Values {
    pub(crate) all: Map<String, Value>,
    /// Makes the error, of a field and a message.
    pub(crate) error: fn(String, String) -> GlueError,
}

impl Values {
    /// The value `name` as `T`; one that is not there is `null`, which an `Option` takes.
    pub fn take<T: DeserializeOwned>(&mut self, name: &str) -> Result<T, GlueError> {
        let v = self.all.remove(name).unwrap_or(Value::Null);
        serde_path_to_error::deserialize(v).map_err(|e| {
            let below = pointer(e.path());
            let below = if below == "/" { "" } else { &below };
            (self.error)(format!("/{name}{below}"), e.inner().to_string())
        })
    }
}

fn inputs(text: &[u8], f: &GlueFn) -> Result<Values, GlueError> {
    let error = |field, message| GlueError::Input { field, message };
    let whole = |message: String| error("/".into(), message);
    let Value::Object(all) = json::read(text).map_err(whole)? else {
        return Err(whole("the inputs are not an object".into()));
    };
    if let Some(k) = all.keys().find(|k| f.inputs.iter().all(|i| i.name != *k)) {
        return Err(error(format!("/{k}"), "there is no such input".into()));
    }
    Ok(Values { all, error })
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
    let r = catch_unwind(AssertUnwindSafe(f)).map_err(|p| {
        let text = p.downcast_ref::<&str>().map(|s| s.to_string());
        let text = text.or_else(|| p.downcast_ref::<String>().cloned());
        // what it panicked with can be anything, and panic once more when it goes. Then what that panic brings is left where it is
        if let Err(p) = catch_unwind(AssertUnwindSafe(move || drop(p))) {
            std::mem::forget(p);
        }
        text.unwrap_or_else(|| "without a text".into())
    });
    INSIDE.set(false);
    r
}

/// Counts the levels while something is written to nowhere, and stops where there are too many: whatever writes goes no deeper then.
struct Levels(usize);

/// No reader takes more than 128, and the output's port is one.
const LEVELS_MAX: usize = 120;

impl Levels {
    fn down(&mut self) -> std::io::Result<()> {
        self.0 += 1;
        match self.0 > LEVELS_MAX {
            true => Err(std::io::ErrorKind::InvalidData.into()),
            false => Ok(()),
        }
    }
    fn up(&mut self) -> std::io::Result<()> {
        self.0 -= 1;
        Ok(())
    }
}

impl serde_json::ser::Formatter for Levels {
    fn begin_array<W: ?Sized + std::io::Write>(&mut self, _: &mut W) -> std::io::Result<()> {
        self.down()
    }
    fn end_array<W: ?Sized + std::io::Write>(&mut self, _: &mut W) -> std::io::Result<()> {
        self.up()
    }
    fn begin_object<W: ?Sized + std::io::Write>(&mut self, _: &mut W) -> std::io::Result<()> {
        self.down()
    }
    fn end_object<W: ?Sized + std::io::Write>(&mut self, _: &mut W) -> std::io::Result<()> {
        self.up()
    }
}

fn too_deep(out: &impl Serialize) -> bool {
    let mut to = serde_json::Serializer::with_formatter(std::io::sink(), Levels(0));
    // any other error comes again where it is told
    out.serialize(&mut to).is_err_and(|e| e.is_io())
}

/// `read` takes the inputs, `run` is the function.
pub fn call<I, P: Params, O: Serialize>(
    (text, given): (&[u8], &[u8]),
    f: &GlueFn,
    read: impl FnOnce(&mut Values) -> Result<I, GlueError>,
    run: impl FnOnce(I, &P) -> Result<O, GlueError>,
) -> Result<Vec<u8>, GlueError> {
    let given: P = params::read(given)?;
    let ins = read(&mut inputs(text, f)?)?;
    // the same answer in both tiers, instead of a broken page here and a broken connection there
    let out = quiet(|| run(ins, &given));
    let out = out.map_err(|e| GlueError::failed(format!("the function panicked: {e}")))??;
    // Asked first: with some ten thousand levels it would end the whole program, by reading it as well as by throwing it away. So it is not thrown away.
    if too_deep(&out) {
        std::mem::forget(out);
        return Err(GlueError::failed("its output is nested too deep"));
    }
    let out = serde_json::to_value(&out).map(json::sorted);
    let out = out.and_then(|v| {
        serde_json::to_vec(&Value::Object(
            [(f.output.0.to_string(), v)].into_iter().collect(),
        ))
    });
    out.map_err(|e| GlueError::failed(format!("its output: {e}")))
}
