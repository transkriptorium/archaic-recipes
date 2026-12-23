//! What the system loads for a program before the program's own first line runs. A function has no use for more than Rust itself needs, however a request for more
//! has come into it: by an attribute, through a macro, from a crate it uses. Looked at when it is built, when it is pushed and when it is served.

/// What Rust's own library needs.
const LIBRARIES: [&str; 3] = ["libc.so.6", "libgcc_s.so.1", "libm.so.6"];

/// The machine's number in a program, and its loader.
const MACHINE: (u16, &str) = if cfg!(target_arch = "aarch64") {
    (183, "/lib/ld-linux-aarch64.so.1")
} else {
    (62, "/lib64/ld-linux-x86-64.so.2")
};

/// Entries by which something is loaded beside the libraries, or from another place.
const NO_PROGRAM_OF_OURS: [(u64, &str); 6] = [
    (15, "RPATH"),
    (29, "RUNPATH"),
    (0x6fff_fefb, "DEPAUDIT"),
    (0x6fff_fefc, "AUDIT"),
    (0x7fff_fffd, "AUXILIARY"),
    (0x7fff_ffff, "FILTER"),
];

const PAGE: u64 = 4096;

fn take(b: &[u8], at: u64, n: u64) -> Option<&[u8]> {
    let from = usize::try_from(at).ok()?;
    b.get(from..from.checked_add(usize::try_from(n).ok()?)?)
}

fn number(b: &[u8], at: u64, n: u64) -> Option<u64> {
    let mut whole = [0; 8];
    whole[..n as usize].copy_from_slice(take(b, at, n)?);
    Some(u64::from_le_bytes(whole))
}

/// A part of the file that lies in memory: where there, where in the file, how much, and how much in memory.
struct Part {
    memory: u64,
    file: u64,
    size: u64,
    whole: u64,
}

struct Read {
    interpreters: Vec<String>,
    needed: Vec<String>,
    /// Entries of `NO_PROGRAM_OF_OURS`.
    others: Vec<&'static str>,
}

fn text(b: &[u8]) -> Option<String> {
    let end = b.iter().position(|c| *c == 0)?;
    Some(crate::walled::clean(&b[..end]))
}

/// `None` for whatever is not as the linker writes it.
fn read(p: &[u8]) -> Option<Read> {
    let ours = p.starts_with(b"\x7fELF\x02\x01") && number(p, 18, 2)? == u64::from(MACHINE.0);
    if !ours || number(p, 54, 2)? != 56 {
        return None;
    }
    let (heads, count) = (number(p, 32, 8)?, number(p, 56, 2)?);
    let (mut parts, mut interpreters, mut lists) = (Vec::<Part>::new(), vec![], vec![]);
    for n in 0..count {
        let h = take(p, heads.checked_add(n * 56)?, 56)?;
        let (kind, file, memory) = (number(h, 0, 4)?, number(h, 8, 8)?, number(h, 16, 8)?);
        let (size, whole) = (number(h, 32, 8)?, number(h, 40, 8)?);
        match kind {
            1 => {
                take(p, file, size)?;
                // in order, and no page of one on a page of another
                let end = |p: &Part| {
                    p.memory
                        .checked_add(p.whole)?
                        .checked_next_multiple_of(PAGE)
                };
                let after = match parts.last() {
                    Some(last) => end(last)?,
                    None => 0,
                };
                let part = Part {
                    memory,
                    file,
                    size,
                    whole,
                };
                end(&part)?;
                if memory - memory % PAGE < after || size > whole {
                    return None;
                }
                parts.push(part);
            }
            2 => lists.push((file, memory, size)),
            3 => interpreters.push(text(take(p, file, size)?)?),
            _ => {}
        }
    }
    // where the loader finds in memory what is at this place of the file
    let at = |memory: u64, n: u64| {
        let part = parts
            .iter()
            .find(|p| memory >= p.memory && memory - p.memory < p.size)?;
        let within = memory - part.memory;
        (within.checked_add(n)? <= part.size).then_some(part.file + within)
    };
    let [(file, memory, size)] = lists[..] else {
        return None;
    };
    if at(memory, size)? != file {
        return None;
    }
    let entries = take(p, file, size)?.as_chunks::<16>().0.iter();
    let entries = entries.map(|e| Some((number(e, 0, 8)?, number(e, 8, 8)?)));
    let entries: Vec<(u64, u64)> = entries.collect::<Option<_>>()?;
    let end = entries.iter().position(|(tag, _)| *tag == 0)?;
    let entries = &entries[..end];
    let one = |tag: u64| {
        let mut all = entries.iter().filter(|(t, _)| *t == tag);
        all.next().filter(|_| all.next().is_none()).map(|(_, v)| *v)
    };
    let size = one(10)?;
    let texts = take(p, at(one(5)?, size)?, size)?;
    let needed = entries.iter().filter(|(t, _)| *t == 1);
    let needed = needed.map(|(_, v)| text(texts.get(usize::try_from(*v).ok()?..)?));
    let other = |(t, _): &(u64, u64)| NO_PROGRAM_OF_OURS.iter().find(|(o, _)| o == t);
    Some(Read {
        interpreters,
        needed: needed.collect::<Option<_>>()?,
        others: entries.iter().filter_map(other).map(|(_, n)| *n).collect(),
    })
}

/// Whether a program loads the C library and what belongs to it, and nothing else.
pub fn nothing_else(program: &[u8]) -> Result<(), String> {
    let r = read(program).ok_or("it is no program as they are built here")?;
    let loader = MACHINE.1;
    if r.interpreters != [loader] {
        let all = r.interpreters.join("`, `");
        return Err(format!(
            "the program is started by `{all}`, not by {loader}"
        ));
    }
    if let Some(o) = r.others.first() {
        return Err(format!(
            "the program has {o}: it would load things from elsewhere"
        ));
    }
    let known =
        |n: &String| LIBRARIES.contains(&n.as_str()) || loader.rsplit('/').next() == Some(n);
    match r.needed.iter().find(|n| !known(n)) {
        Some(n) => Err(format!("the program loads `{n}`, which no function may")),
        None => Ok(()),
    }
}
