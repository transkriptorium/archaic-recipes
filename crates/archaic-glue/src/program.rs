//! A function as a program of its own: one call, from stdin to stdout. It opens nothing and listens nowhere; what stands between it and the network starts
//! it anew for every call.
use crate::{Function, GlueError, GlueFn};
use serde::{Deserialize, Serialize};
use std::io::Read;

/// The first line of stdin; what it counts follows, one after the other.
#[derive(Debug, Serialize, Deserialize)]
pub struct Head {
    pub inputs: usize,
    pub params: usize,
    /// Link and length of each image.
    pub images: Vec<(String, usize)>,
}

/// The link a function sees for an image that comes with the call, by its port. It leads nowhere, and is the same in every host, so the function's output is too.
pub fn sent_with_the_call(port: &str) -> String {
    format!("https://call.invalid/{port}")
}

/// One call as the program reads it; `images` by their links.
pub fn pack(inputs: &[u8], params: &[u8], images: &[(String, Vec<u8>)]) -> Vec<u8> {
    let head = Head {
        inputs: inputs.len(),
        params: params.len(),
        images: images.iter().map(|(p, b)| (p.clone(), b.len())).collect(),
    };
    let mut out = serde_json::to_vec(&head).expect("plain data");
    out.push(b'\n');
    out.extend_from_slice(inputs);
    out.extend_from_slice(params);
    images.iter().for_each(|(_, b)| out.extend_from_slice(b));
    out
}

fn call(f: &GlueFn) -> Result<Vec<u8>, GlueError> {
    let mut all = vec![];
    let read = std::io::stdin().read_to_end(&mut all);
    read.map_err(GlueError::failed)?;
    let broken = || GlueError::failed("the call can't be read");
    let end = all.iter().position(|b| *b == b'\n').ok_or_else(broken)?;
    let head: Head = serde_json::from_slice(&all[..end]).map_err(GlueError::failed)?;
    let mut rest = &all[end + 1..];
    let mut take = |n: usize| {
        let (part, more) = rest.split_at_checked(n)?;
        rest = more;
        Some(part)
    };
    let inputs = take(head.inputs).ok_or_else(broken)?;
    let params = take(head.params).ok_or_else(broken)?;
    let image = |(uri, n): (String, usize)| Some((uri, take(n)?.into()));
    let images: Option<archaic_ports::Fetched> = head.images.into_iter().map(image).collect();
    archaic_ports::with_images(images.ok_or_else(broken)?, || (f.call_json)(inputs, params))
}

/// The whole `main` of the program of a function: `signature` and `openapi` print what it is, `call` runs it once. The answer is the last line of stdout,
/// so a function may print; the program ends with 0 for an output and 1 for an error.
pub fn program<F: Function>() {
    let f = F::ENTRY;
    let (code, answer) = match std::env::args().nth(1).as_deref() {
        Some("signature") => (0, f.signature().to_string()),
        Some("openapi") => (0, (f.openapi)().to_string()),
        Some("call") => match call(f) {
            Ok(out) => (0, String::from_utf8_lossy(&out).into_owned()),
            Err(e) => (1, serde_json::json!(e).to_string()),
        },
        _ => {
            eprintln!(
                "{}@{}: expected signature, openapi or call",
                f.name, f.version
            );
            std::process::exit(2);
        }
    };
    println!("\n{answer}");
    std::process::exit(code);
}
