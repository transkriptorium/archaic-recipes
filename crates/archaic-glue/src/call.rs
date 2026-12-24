//! One call, bytes in and bytes out: the same path in the host's process and in a service, so that moving a function changes no output.
use crate::{GlueError, GlueFn, Params, json, params};
use archaic_ports::Port;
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

/// Whether it can be written, or why not.
fn can_be_written(out: &impl Serialize) -> Result<(), String> {
    let mut to = serde_json::Serializer::with_formatter(std::io::sink(), Levels(0));
    out.serialize(&mut to).map_err(|e| match e.is_io() {
        true => "its output is nested too deep".into(),
        false => format!("its output: {e}"),
    })
}

/// Level by level, and not one within the other.
fn throw_away(out: impl Port) {
    let mut all = vec![];
    out.take_apart(&mut all);
    while let Some(v) = all.pop() {
        match v {
            Value::Array(a) => all.extend(a),
            Value::Object(m) => all.extend(m.into_iter().map(|(_, v)| v)),
            _ => {}
        }
    }
}

/// `read` takes the inputs, `run` is the function.
pub fn call<I, P: Params, O: Port>(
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
    // Asked first: with some ten thousand levels it would end the whole program, by reading it as well as by throwing it away. Whatever stopped the writing, nobody has
    // seen what is behind it.
    if let Err(e) = can_be_written(&out) {
        throw_away(out);
        return Err(GlueError::failed(e));
    }
    let out = serde_json::to_value(&out).map(json::sorted);
    let out = out.and_then(|v| {
        serde_json::to_vec(&Value::Object(
            [(f.output.0.to_string(), v)].into_iter().collect(),
        ))
    });
    out.map_err(|e| GlueError::failed(format!("its output: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use archaic_ports::{Line, Lines, Reading, Word};

    /// Whatever stops the writing, what is behind it is deep all the same, and must not be dropped level within level.
    #[test]
    fn an_output_with_two_faults_is_an_error_and_no_overflow() {
        struct Nothing;
        impl Params for Nothing {
            const SCHEMA: &'static str = "{}";
            const RULES: &'static [params::Rule] = &[];
            fn read(_: &mut Values) -> Result<Self, GlueError> {
                Ok(Nothing)
            }
        }
        const F: GlueFn = GlueFn {
            name: "f",
            version: "1.0.0",
            krate: "",
            inputs: &[],
            output: ("page", "pool"),
            params_schema: "{}",
            call_json: |_, _| unreachable!(),
            openapi: || Value::Null,
        };
        let deep = || (0..300_000).fold(Value::Null, |v, _| Value::Array(vec![v]));
        let of = move |field: &'static str, wc: f64| {
            let run = move |(), _: &Nothing| {
                let mut first = Reading::new(0, "a", wc);
                if field == "wc" {
                    first.rest.insert("wc".into(), 1.into());
                }
                let mut last = Reading::new(1, "b", 0.5);
                last.rest.insert("new".into(), deep());
                let word = Word::new(vec![first, last]);
                Ok(Lines::new(vec![Line::new("l", vec![word])]))
            };
            call((b"{}", b""), &F, |_| Ok(()), run)
                .unwrap_err()
                .to_string()
        };
        let small = std::thread::Builder::new().stack_size(256 << 10);
        let work = move || {
            assert!(of("", 0.5).contains("too deep"));
            for e in [of("", 7.0), of("wc", 0.5)] {
                assert!(e.contains("its output: "), "{e}");
            }
        };
        small.spawn(work).unwrap().join().unwrap();
    }

    /// On a small stack, where a hundredth of these levels would do.
    #[test]
    fn what_is_nested_without_end_goes_without_a_trace() {
        let small = std::thread::Builder::new().stack_size(256 << 10);
        let work = || {
            let deep = |levels: usize| {
                (0..levels).fold(Value::Null, |v, n| match n % 2 {
                    0 => Value::Array(vec![v]),
                    _ => Value::Object([("a".to_string(), v)].into_iter().collect()),
                })
            };
            let too_deep = |v: &Value| can_be_written(v).is_err();
            assert!(!too_deep(&deep(120)) && too_deep(&deep(121)));
            let many = 300_000;
            let v = vec![Some(deep(many)), None, Some(deep(many))];
            assert!(can_be_written(&v).is_err());
            throw_away(v);
            // in a field that this version has no name for
            let mut r = Reading::new(0, "a", 0.5);
            r.rest.insert("new".into(), deep(many));
            let mut page = Lines::new(vec![Line::new("l", vec![Word::new(vec![r])])]);
            page.rest.insert("new".into(), deep(many));
            assert!(can_be_written(&page).is_err());
            throw_away(page);
        };
        small.spawn(work).unwrap().join().unwrap();
    }
}
