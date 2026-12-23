//! Runs a program behind walls, with a limit on its time and on what it says. The walls go up in a process between this one and the program
//! (`glue walls`), because a program with threads can't close itself.
use crate::walls::{Walls, close};
use rustix::process::{Pid, Signal, kill_process_group};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// The longest line that is passed on, in bytes.
const LINE: usize = 4096;

pub struct Job<'a> {
    /// This program.
    pub glue: &'a Path,
    pub walls: Walls,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// All of its environment.
    pub env: Vec<(&'static str, String)>,
    pub dir: &'a Path,
    pub stdin: Vec<u8>,
    pub time: Duration,
    /// Of stdout and stderr each, in bytes.
    pub output: usize,
}

#[derive(Debug, PartialEq)]
pub enum Stop {
    Timeout,
    TooMuchOutput,
    Other(String),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => write!(f, "timeout"),
            Self::TooMuchOutput => write!(f, "too much output"),
            Self::Other(e) => write!(f, "{e}"),
        }
    }
}

/// Ends the program with all it started, however this function is left.
struct Group(Option<Pid>);

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(p) = self.0 {
            let _ = kill_process_group(p, Signal::KILL);
        }
    }
}

/// Without what a terminal or a page would obey instead of show: control characters, and the marks that turn the direction of a text.
pub fn clean(line: &[u8]) -> String {
    let turns = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let text = String::from_utf8_lossy(line);
    let shown = text
        .chars()
        .filter(|c| *c == '\t' || !c.is_control() && !turns(*c));
    shown.collect()
}

async fn all(mut from: impl AsyncRead + Unpin, max: usize) -> Result<Vec<u8>, Stop> {
    let mut out = vec![];
    let n = (&mut from).take(max as u64 + 1).read_to_end(&mut out).await;
    match n {
        Ok(n) if n > max => Err(Stop::TooMuchOutput),
        Ok(_) => Ok(out),
        Err(e) => Err(Stop::Other(e.to_string())),
    }
}

async fn lines(
    mut from: impl AsyncRead + Unpin,
    max: usize,
    mut say: impl FnMut(String),
) -> Result<(), Stop> {
    let (mut seen, mut line, mut buf) = (0, vec![], [0; 8192]);
    loop {
        let n = from.read(&mut buf).await;
        let n = n.map_err(|e| Stop::Other(e.to_string()))?;
        if n == 0 {
            break;
        }
        seen += n;
        for b in &buf[..n] {
            match b {
                b'\n' => say(clean(&std::mem::take(&mut line))),
                // the rest of a line that is too long is dropped
                b if line.len() < LINE => line.push(*b),
                _ => {}
            }
        }
        if seen > max {
            return Err(Stop::TooMuchOutput);
        }
    }
    if !line.is_empty() {
        say(clean(&line));
    }
    Ok(())
}

/// Runs it; `say` gets its stderr line by line, the answer is its stdout.
pub async fn run(job: Job<'_>, say: impl FnMut(String)) -> Result<(ExitStatus, Vec<u8>), Stop> {
    let other = |e: &dyn std::fmt::Display| Stop::Other(e.to_string());
    let walls = serde_json::to_string(&job.walls).map_err(|e| other(&e))?;
    let mut c = Command::new(job.glue);
    c.args(["walls", &walls]).arg(&job.program).args(&job.args);
    c.env_clear().envs(job.env).current_dir(job.dir);
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c.process_group(0).kill_on_drop(true);
    let mut child = c.spawn().map_err(|e| other(&e))?;
    let _group = Group(child.id().and_then(|p| Pid::from_raw(p as i32)));
    let (mut to, out, err) = (
        child.stdin.take().expect("piped"),
        child.stdout.take().expect("piped"),
        child.stderr.take().expect("piped"),
    );
    let work = async {
        let feed = async move {
            // a program that does not read to the end is no mistake
            let _ = to.write_all(&job.stdin).await;
            Ok(())
        };
        let ((), out, ()) =
            tokio::try_join!(feed, all(out, job.output), lines(err, job.output, say))?;
        let status = child.wait().await.map_err(|e| other(&e))?;
        Ok((status, out))
    };
    let r = tokio::time::timeout(job.time, work).await;
    r.unwrap_or(Err(Stop::Timeout))
}

/// `glue walls <json> <program> <args>`: closes this process and becomes the program. Comes back only with an error.
pub fn inside(args: &[String]) -> String {
    use std::os::unix::process::CommandExt;
    let [walls, program, args @ ..] = args else {
        return "glue walls <json> <program> <args>".into();
    };
    let walls: Walls = match serde_json::from_str(walls) {
        Ok(w) => w,
        Err(e) => return e.to_string(),
    };
    // it gets stdin, stdout and stderr; whatever else is open here closes when it starts
    let cloexec = libc::CLOSE_RANGE_CLOEXEC;
    if unsafe { libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, cloexec) } != 0 {
        return format!("close_range: {}", std::io::Error::last_os_error());
    }
    if let Err(e) = close(&walls) {
        return e;
    }
    let e = std::process::Command::new(program).args(args).exec();
    format!("{program}: {e}")
}
