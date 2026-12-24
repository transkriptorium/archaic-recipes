//! What one call may have, and the call of a function that is linked into its host. It is held to what the same function may have as a service (`glue serve`), with the
//! same words, so that a recipe does the same wherever its functions run.
//!
//! Two things can't be the same. A host can't take memory away from a part of itself: a function that is linked may use what the host has. And a thread can't be ended: a
//! call that takes too long ends the page, but its thread goes on. See `never_ended`.
use crate::{GlueError, GlueFn};
use archaic_ports::{Fetched, with_images};
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;

/// The inputs of a call as JSON: about 50,000 words.
pub const JSON_MAX: usize = 8 << 20;
/// All images of a call together.
pub const IMAGES_MAX: usize = 64 << 20;
/// What it gives, as JSON.
pub const OUTPUT_MAX: usize = 8 << 20;
pub const TIME_MAX: Duration = Duration::from_secs(60);
/// So many calls of one function may go on after their time. Each keeps a processor busy.
const NEVER_ENDED_MAX: usize = 2;

pub fn took_too_long(time: Duration) -> GlueError {
    GlueError::failed(format!("it took longer than {} s", time.as_secs()))
}

pub fn gave_too_much() -> GlueError {
    GlueError::failed(format!("it gave more than {} MiB", OUTPUT_MAX >> 20))
}

/// Of calls that went on after their time and have not ended yet, by function.
static LATE: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

fn late() -> MutexGuard<'static, BTreeMap<String, usize>> {
    LATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The linked functions (`name@version`) with calls that should have ended and still run, and how many: so many processors this program has lost to them. At two of
/// them a function is not called here any more.
pub fn never_ended() -> BTreeMap<String, usize> {
    late().clone()
}

/// Whether a call is in time, late or done: told by whoever comes first, the one who waits or the call itself.
#[derive(PartialEq)]
enum Is {
    On,
    Late,
    Done,
}

/// Calls a function that is linked into this program. `images` by their links. It blocks: not for a thread of a runtime.
pub fn call_here(
    f: &'static GlueFn,
    inputs: Vec<u8>,
    params: Vec<u8>,
    images: Fetched,
) -> Result<Vec<u8>, GlueError> {
    call_within(f, (inputs, params, images), TIME_MAX)
}

/// `call_here` with another time, for tests.
#[doc(hidden)]
pub fn call_within(
    f: &'static GlueFn,
    (inputs, params, images): (Vec<u8>, Vec<u8>, Fetched),
    time: Duration,
) -> Result<Vec<u8>, GlueError> {
    if inputs.len() > JSON_MAX {
        return Err(GlueError::TooLarge {
            limit_bytes: JSON_MAX,
        });
    }
    if images.values().map(|b| b.len()).sum::<usize>() > IMAGES_MAX {
        return Err(GlueError::TooLarge {
            limit_bytes: IMAGES_MAX,
        });
    }
    let name = format!("{}@{}", f.name, f.version);
    let n = late().get(&name).copied().unwrap_or(0);
    if n >= NEVER_ENDED_MAX {
        return Err(GlueError::failed(format!(
            "it is not called any more, as {n} of its calls never ended"
        )));
    }
    let (to, from) = mpsc::channel();
    let is = std::sync::Arc::new(Mutex::new(Is::On));
    let (its, own) = (is.clone(), name.clone());
    let work = move || {
        let out = with_images(images, || (f.call_json)(&inputs, &params));
        let mut is = its.lock().unwrap_or_else(PoisonError::into_inner);
        if *is == Is::Late {
            let mut all = late();
            let n = all.get(&own).map_or(0, |n| n - 1);
            match n {
                0 => drop(all.remove(&own)),
                n => drop(all.insert(own, n)),
            }
        }
        *is = Is::Done;
        let _ = to.send(out);
    };
    // as much stack as the program of a service has
    let thread = std::thread::Builder::new()
        .name(format!("glue {name}"))
        .stack_size(8 << 20);
    thread.spawn(work).map_err(GlueError::failed)?;
    let out = match from.recv_timeout(time) {
        Ok(out) => out?,
        Err(_) => {
            let mut is = is.lock().unwrap_or_else(PoisonError::into_inner);
            // it may have ended while the time did
            if *is == Is::On {
                *is = Is::Late;
                let mut all = late();
                let n = all.entry(name.clone()).or_default();
                *n += 1;
                eprintln!(
                    "a call of the glue function {name} goes on after its time; that makes {n}, and each keeps a processor busy"
                );
            }
            return Err(took_too_long(time));
        }
    };
    match out.len() > OUTPUT_MAX {
        true => Err(gave_too_much()),
        false => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    static GO_ON: AtomicBool = AtomicBool::new(true);

    /// It ends when it is told to, so that this test leaves nothing behind.
    static WAITS: GlueFn = GlueFn {
        name: "waits",
        version: "1.0.0",
        krate: "",
        inputs: &[],
        output: ("out", "json"),
        params_schema: "{}",
        call_json: |inputs, _| {
            while inputs == b"wait" && GO_ON.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(b"{}".to_vec())
        },
        openapi: || serde_json::Value::Null,
    };

    #[test]
    fn a_call_without_end_ends_the_page_and_after_two_the_function_is_left_alone() {
        let short = Duration::from_millis(50);
        let of = |what: &[u8]| call_within(&WAITS, (what.to_vec(), vec![], Fetched::new()), short);
        let busy = || never_ended().get("waits@1.0.0").copied();
        assert_eq!((of(b"go"), busy()), (Ok(b"{}".to_vec()), None));
        for n in 1..=2 {
            assert_eq!(of(b"wait"), Err(took_too_long(short)));
            assert_eq!(busy(), Some(n));
        }
        // also one that would end
        let e = of(b"go").unwrap_err().to_string();
        assert!(
            e.contains("not called any more") && e.contains("2 of its calls"),
            "{e}"
        );
        // they end after all, and it is called again
        GO_ON.store(false, SeqCst);
        while busy().is_some() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(of(b"go").is_ok());
    }
}
