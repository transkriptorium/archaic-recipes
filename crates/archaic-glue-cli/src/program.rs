//! The program of a function, and the one way it is started: by the service, by a replay and right after it was compiled. Each time it is a new process
//! behind walls, whose only ways to the rest of the world are what it is given on stdin and what it says. What it says is anybody's, and read so.
use crate::walled::{Job, Stop, run};
use crate::walls::{LIBRARIES, Walls};
use archaic_glue::{GlueError, OUTPUT_MAX, gave_too_much, took_too_long};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What a function says of itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signature {
    pub name: String,
    pub version: String,
    pub inputs: BTreeMap<String, String>,
    /// Inputs a recipe may leave unwired.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub optional: BTreeSet<String>,
    pub outputs: BTreeMap<String, String>,
    pub params_schema: Json,
}

impl Signature {
    pub fn takes_an_image(&self) -> bool {
        self.inputs.values().any(|t| t == "image")
    }

    /// The most a call may use, in MiB: with an image that is unpacked, or without.
    pub fn memory_mib(&self) -> u64 {
        if self.takes_an_image() { 2048 } else { 512 }
    }

    /// Calls that run at once in one service.
    pub fn at_once(&self) -> usize {
        archaic_glue::at_once(self.takes_an_image())
    }

    /// What the container of the service needs, in MiB, so that no call can end it: all calls at their limit, the images on their way through, and `glue`.
    pub fn container_mib(&self) -> u64 {
        let images = if self.takes_an_image() { 3 * 64 } else { 0 };
        self.at_once() as u64 * (self.memory_mib() + images) + 256
    }
}

pub struct Program<'a> {
    /// This program, which puts up the walls.
    pub glue: &'a Path,
    pub path: &'a Path,
    /// The longest one call may take.
    pub time: Duration,
    /// The most it may use, in MiB.
    pub memory_mib: u64,
}

/// Why a program gave no answer.
#[derive(Debug, PartialEq)]
pub enum NoAnswer {
    Stopped(Stop),
    /// How it ended, and the last thing it said on stderr, which can quote a page.
    Ended(String, String),
}

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped(s) => write!(f, "{s}"),
            Self::Ended(how, _) => write!(f, "it ended with {how} and no answer"),
        }
    }
}

impl NoAnswer {
    /// What the function did to get here, in the words of a call that is linked; `None` when it was not the function.
    pub fn own(&self, time: Duration) -> Option<GlueError> {
        match self {
            Self::Stopped(Stop::Timeout) => Some(took_too_long(time)),
            Self::Stopped(Stop::TooMuchOutput) => Some(gave_too_much()),
            Self::Stopped(Stop::Other(_)) => None,
            // it crashed or took more memory than there is; nothing of what it said, which can quote the page
            Self::Ended(..) => Some(GlueError::failed(self)),
        }
    }
}

impl Program<'_> {
    /// Its answer, and whether that is an output or an error. `stdin`: see `archaic_glue::pack`.
    pub async fn ask(&self, what: &str, stdin: Vec<u8>) -> Result<(bool, Json), NoAnswer> {
        let (ok, text) = self.text(what, stdin).await?;
        // nested deeper than 128 it is refused by the reader
        let v = serde_json::from_str(text.get());
        v.map(|v| (ok, v))
            .map_err(|_| NoAnswer::Ended("an answer that can't be read".into(), String::new()))
    }

    /// The same as it is written: a page as a value takes many times its text.
    pub async fn text(
        &self,
        what: &str,
        stdin: Vec<u8>,
    ) -> Result<(bool, Box<RawValue>), NoAnswer> {
        let read = LIBRARIES.iter().map(PathBuf::from);
        let job = Job {
            glue: self.glue,
            walls: Walls {
                read: read.chain([self.path.into()]).collect(),
                write: vec![],
                processes: None,
                memory: self.memory_mib << 20,
                file: 0,
            },
            program: self.path.into(),
            args: vec![what.into()],
            env: vec![],
            dir: Path::new("/"),
            stdin,
            time: self.time,
            // an output, and what the function printed before it
            output: OUTPUT_MAX + (1 << 20),
        };
        let mut said = String::new();
        let ended = run(job, |l| said = l).await;
        let (status, out) = ended.map_err(NoAnswer::Stopped)?;
        // the answer is its last line: before it stands what the function itself printed
        let last = out.trim_ascii_end().rsplit(|b| *b == b'\n').next();
        let answer = serde_json::from_slice(last.unwrap_or_default()).ok();
        match (status.code(), answer) {
            (Some(code @ (0 | 1)), Some(v)) => Ok((code == 0, v)),
            _ => Err(NoAnswer::Ended(status.to_string(), said)),
        }
    }

    /// Its signature, if it can be true.
    pub async fn signature(&self) -> Result<Signature, String> {
        let v = self.ask("signature", vec![]).await;
        let (_, v) = v.map_err(|e| match e {
            // it has seen no page yet, and what it says can be that the walls can't be put up here
            NoAnswer::Ended(how, said) => format!("its signature: it ended with {how}: {said}"),
            e => format!("its signature: {e}"),
        })?;
        let s: Signature = serde_json::from_value(v).map_err(|e| format!("its signature: {e}"))?;
        let good = |(p, t): (&String, &String)| {
            let word = p.len() <= 64 && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            word && ["pool", "image", "json"].contains(&t.as_str())
        };
        let named = crate::check::good_name(&s.name) && crate::check::good_version(&s.version);
        match named && s.outputs.len() == 1 && s.inputs.iter().chain(&s.outputs).all(good) {
            true => Ok(s),
            false => Err("its signature can't be used".into()),
        }
    }
}
