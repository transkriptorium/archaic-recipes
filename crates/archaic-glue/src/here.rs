//! What one call may have, and the call of a function that is linked into its host. It is held to what the same function may have as a service (`glue serve`), with the
//! same words, so that a recipe does the same wherever its functions run.
//!
//! Not everything can be the same:
//!
//! - A host can't take memory away from a part of itself: a function that is linked may use what the host has.
//! - A thread can't be ended: a call that takes too long ends the page, but its thread goes on. See `never_ended`.
//! - What ends a service's program ends the host: `std::process::exit`, `abort`, a stack that is used up, a panic in the destructor of a `thread_local!`.
//! - A service's program is new for each call. Here a `static` keeps its value, and a thread that the function starts goes on.
//! - What a function prints goes where the host prints, and can be a page's words.
use crate::{GlueError, GlueFn};
use archaic_ports::{Fetched, with_images};
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// The inputs of a call as JSON: about 50,000 words.
pub const JSON_MAX: usize = 8 << 20;
/// All images of a call together.
pub const IMAGES_MAX: usize = 64 << 20;
/// The params as JSON. A service gets them in a header.
pub const PARAMS_MAX: usize = 64 << 10;
/// What it gives, as JSON.
pub const OUTPUT_MAX: usize = 8 << 20;
pub const TIME_MAX: Duration = Duration::from_secs(60);
/// For a call to get its turn.
pub const TURN_TIME: Duration = Duration::from_secs(20);

/// Calls of one function that run at once, here and as a service: with an image each may take more.
pub fn at_once(takes_an_image: bool) -> usize {
    if takes_an_image { 2 } else { 4 }
}

pub fn took_too_long(time: Duration) -> GlueError {
    GlueError::failed(format!("it took longer than {} s", time.as_secs()))
}

pub fn gave_too_much() -> GlueError {
    GlueError::failed(format!("it gave more than {} MiB", OUTPUT_MAX >> 20))
}

/// The calls of one function that are here.
#[derive(Clone, Copy, Default)]
struct Here {
    /// Those that have a turn.
    on: usize,
    /// Of these, the ones that go on after their time. They keep their turn.
    late: usize,
    /// When the last of them became late.
    lost: Option<Instant>,
}

/// By function, `name@version`.
static HERE: Mutex<BTreeMap<String, Here>> = Mutex::new(BTreeMap::new());
/// Somebody has given a turn back.
static TURN: Condvar = Condvar::new();

fn all() -> MutexGuard<'static, BTreeMap<String, Here>> {
    HERE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The linked functions (`name@version`) with calls that should have ended and still run, and how many: so many processors this program has lost to them. When all turns
/// of a function are lost, a call of it waits for its turn in vain.
pub fn never_ended() -> BTreeMap<String, usize> {
    let late = all()
        .iter()
        .map(|(name, h)| (name.clone(), h.late))
        .collect::<Vec<_>>();
    late.into_iter().filter(|(_, n)| *n > 0).collect()
}

/// Waits for a turn of this function and takes it. A host calls from many threads: without turns all of them could be lost at once.
fn turn(name: &str, turns: usize, wait: Duration) -> Result<(), GlueError> {
    let until = Instant::now() + wait;
    let mut all = all();
    loop {
        let h = all.entry(name.into()).or_default();
        if h.on < turns {
            h.on += 1;
            return Ok(());
        }
        // all are lost: whoever comes later waits only as long as the first one, or a run of a thousand pages would wait a thousand times
        let lost = h.lost.filter(|_| h.late >= turns).map(|t| t + wait);
        let end = lost.map_or(until, |l| l.min(until));
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            // only now: a call that is a moment late gives its turn back
            return Err(match h.late {
                n if n >= turns => GlueError::failed(format!(
                    "it is not called any more, as {n} of its calls never ended"
                )),
                _ => GlueError::failed("it got no turn in time"),
            });
        }
        let woken = TURN.wait_timeout(all, left);
        all = woken.unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// Gives the turn back when the call is over, however it ended.
struct Turn {
    name: String,
    is: Arc<Mutex<Is>>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut is = self.is.lock().unwrap_or_else(PoisonError::into_inner);
        let mut all = all();
        if let Some(h) = all.get_mut(&self.name) {
            h.on -= 1;
            h.late -= usize::from(*is == Is::Late);
        }
        *is = Is::Done;
        TURN.notify_all();
    }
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
    call_within(f, (inputs, params, images), (TIME_MAX, TURN_TIME))
}

/// `call_here` with other times for the call and for its turn, for tests.
#[doc(hidden)]
pub fn call_within(
    f: &'static GlueFn,
    (inputs, params, images): (Vec<u8>, Vec<u8>, Fetched),
    (time, wait): (Duration, Duration),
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
    turn(
        &name,
        at_once(f.inputs.iter().any(|i| i.kind == "image")),
        wait,
    )?;
    let is = Arc::new(Mutex::new(Is::On));
    let own = Turn {
        name: name.clone(),
        is: is.clone(),
    };
    let (to, from) = mpsc::channel();
    let work = move || {
        let out = with_images(images, || (f.call_json)(&inputs, &params));
        // before the answer: whoever has it may call again
        drop(own);
        let _ = to.send(out);
    };
    // as much stack as the program of a service has
    let thread = std::thread::Builder::new()
        .name(format!("glue {name}"))
        .stack_size(8 << 20);
    // without a thread `work` is dropped, and its turn with it
    thread.spawn(work).map_err(GlueError::failed)?;
    let out = match from.recv_timeout(time) {
        Ok(out) => out?,
        // its thread is gone, and has given its turn back
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(GlueError::failed("the function panicked: without a text"));
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let mut is = is.lock().unwrap_or_else(PoisonError::into_inner);
            // it may have ended while the time did
            if *is == Is::On {
                *is = Is::Late;
                let mut all = all();
                let h = all.entry(name.clone()).or_default();
                h.late += 1;
                h.lost = Some(Instant::now());
                eprintln!(
                    "a call of the glue function {name} goes on after its time; that makes {}, and each keeps a processor busy",
                    h.late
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
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    const SHORT: Duration = Duration::from_millis(50);
    const LONG: Duration = Duration::from_secs(60);

    /// Does what its inputs say. What waits ends when `go_on` is over, so that a test leaves nothing behind.
    const fn one(name: &'static str, call_json: crate::CallJson) -> GlueFn {
        GlueFn {
            name,
            version: "1.0.0",
            krate: "",
            inputs: &[],
            output: ("out", "json"),
            params_schema: "{}",
            call_json,
            openapi: || serde_json::Value::Null,
        }
    }

    fn call(
        f: &'static GlueFn,
        what: &str,
        times: (Duration, Duration),
    ) -> Result<Vec<u8>, GlueError> {
        call_within(f, (what.into(), vec![], Fetched::new()), times)
    }

    fn late(f: &GlueFn) -> Option<usize> {
        never_ended().get(&format!("{}@1.0.0", f.name)).copied()
    }

    fn until(done: impl Fn() -> bool) {
        while !done() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn calls_without_end_keep_their_turns_and_then_the_function_is_left_alone() {
        static GO: Mutex<()> = Mutex::new(());
        static F: GlueFn = one("waits", |what, _| {
            if what == b"wait" {
                drop(GO.lock());
            }
            Ok(b"{}".to_vec())
        });
        let held = GO.lock().unwrap();
        assert_eq!(
            (call(&F, "go", (SHORT, SHORT)), late(&F)),
            (Ok(b"{}".to_vec()), None)
        );
        // many at once, as a host calls: no more are lost than there are turns, and the others hear why once their time to wait is over
        let wait = SHORT * 6;
        let said: Vec<_> = std::thread::scope(|s| {
            let all: Vec<_> = (0..10)
                .map(|_| s.spawn(move || call(&F, "wait", (SHORT, wait))))
                .collect();
            all.into_iter()
                .map(|t| t.join().unwrap().unwrap_err().to_string())
                .collect()
        });
        let long = said.iter().filter(|e| e.contains("longer than")).count();
        let alone = said
            .iter()
            .filter(|e| e.contains("not called any more, as 4 of its calls"))
            .count();
        assert_eq!((long, alone, late(&F)), (4, 6, Some(4)), "{said:?}");
        // also one that would end
        assert!(call(&F, "go", (LONG, SHORT)).is_err());
        // they end after all, and it is called again
        drop(held);
        until(|| late(&F).is_none());
        assert!(call(&F, "go", (LONG, LONG)).is_ok());
    }

    /// A run of a thousand pages must not wait a thousand times for a function that is lost.
    #[test]
    fn who_comes_when_all_turns_are_lost_waits_no_longer_than_the_first() {
        static GO: Mutex<()> = Mutex::new(());
        static F: GlueFn = one("lost", |_, _| {
            drop(GO.lock());
            Ok(b"{}".to_vec())
        });
        let held = GO.lock().unwrap();
        std::thread::scope(|s| (0..4).for_each(|_| drop(s.spawn(|| call(&F, "", (SHORT, LONG))))));
        assert_eq!(late(&F), Some(4));
        let start = Instant::now();
        let wait = Duration::from_millis(400);
        for _ in 0..10 {
            let e = call(&F, "", (LONG, wait)).unwrap_err().to_string();
            assert!(e.contains("not called any more"), "{e}");
        }
        assert!(start.elapsed() < wait * 3, "{:?}", start.elapsed());
        // a turn that comes back is taken, however long ago they were lost
        drop(held);
        until(|| late(&F).is_none());
        assert!(call(&F, "", (LONG, Duration::ZERO)).is_ok());
    }

    /// All four can be a moment late at once, and a turn is free again right after.
    #[test]
    fn calls_that_are_a_moment_late_cost_no_other_call_its_turn() {
        static F: GlueFn = one("brisk", |_, _| {
            std::thread::sleep(Duration::from_millis(2));
            Ok(b"{}".to_vec())
        });
        let few = Duration::from_millis(3);
        let refused: usize = std::thread::scope(|s| {
            let work = || (0..250).filter_map(|_| call(&F, "", (few, LONG)).err());
            let count = move || {
                work()
                    .filter(|e| e.to_string().contains("not called"))
                    .count()
            };
            let all: Vec<_> = (0..16).map(|_| s.spawn(count)).collect();
            all.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(refused, 0);
    }

    #[test]
    fn four_run_at_once_and_the_others_wait_for_their_turn() {
        static ON: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);
        static F: GlueFn = one("slow", |_, _| {
            MOST.fetch_max(ON.fetch_add(1, SeqCst) + 1, SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            ON.fetch_sub(1, SeqCst);
            Ok(b"{}".to_vec())
        });
        let of = |n: usize, wait: Duration| -> usize {
            std::thread::scope(|s| {
                let all: Vec<_> = (0..n)
                    .map(|_| s.spawn(move || call(&F, "", (LONG, wait))))
                    .collect();
                all.into_iter()
                    .map(|t| t.join().unwrap())
                    .filter(Result::is_ok)
                    .count()
            })
        };
        assert_eq!(of(40, LONG), 40);
        assert_eq!(MOST.load(SeqCst), 4);
        // who gets none in time hears it
        static GO: Mutex<()> = Mutex::new(());
        static HELD: GlueFn = one("held", |_, _| {
            drop(GO.lock());
            Ok(b"{}".to_vec())
        });
        let held = GO.lock().unwrap();
        std::thread::scope(|s| {
            let four: Vec<_> = (0..4)
                .map(|_| s.spawn(|| call(&HELD, "", (LONG, LONG))))
                .collect();
            until(|| all().get("held@1.0.0").is_some_and(|h| h.on == 4));
            let e = call(&HELD, "", (LONG, SHORT)).unwrap_err().to_string();
            assert!(e.contains("no turn"), "{e}");
            drop(held);
            assert!(four.into_iter().all(|t| t.join().unwrap().is_ok()));
        });
        assert_eq!(late(&HELD), None);
    }

    /// Outside of a function's own frame nothing catches it: the thread ends, and that is no call that goes on.
    #[test]
    fn a_thread_that_ends_without_an_answer_is_not_late() {
        static F: GlueFn = one("gone", |_, _| panic!("no words"));
        for _ in 0..6 {
            let e = call(&F, "", (LONG, LONG)).unwrap_err().to_string();
            assert!(e.contains("the function panicked"), "{e}");
        }
        assert_eq!(late(&F), None);
    }
}
