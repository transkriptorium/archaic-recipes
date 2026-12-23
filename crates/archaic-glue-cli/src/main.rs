use archaic_glue_cli::builder::Builder;
use archaic_glue_cli::check::check;
use archaic_glue_cli::compile::{Compiler, Said, vendor};
use archaic_glue_cli::image::{BASE, Registry, catalogue};
use archaic_glue_cli::publisher::{Publisher, router};
use archaic_glue_cli::receipt::{Facts, Key, now};
use archaic_glue_cli::rustc::{self, CALLED};
use archaic_glue_cli::serve::{CALL_TIME, Images, Service};
use archaic_glue_cli::{closed, listen, scaffold, walled};
use clap::{Args, Parser, Subcommand};
use std::path::{Path, PathBuf};

/// Makes, checks, builds and publishes glue functions.
#[derive(Parser)]
#[command(name = "glue", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Push {
    /// Where the images go, `<registry>/<path>`; each function has its repository `glue-<name>` under it.
    // asked for when one of these is given, and by `publisher` always; `required` would ask every `build` for it
    #[arg(long, required = false)]
    registry: String,
    /// The image under every service, by digest.
    #[arg(long, default_value = BASE)]
    base: String,
    /// A file with `user:password`.
    #[arg(long, requires = "registry")]
    registry_auth_file: Option<PathBuf>,
    /// Speak http to the registry: for one on this machine.
    #[arg(long, requires = "registry")]
    plain_http: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Makes glue/<name>/ with a function that works, and its line in crates/glue-registry.
    New {
        name: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Writes the crates of glue/ into crates/glue-registry/Cargo.toml.
    Sync {
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Says whether the crate in a folder keeps the rules.
    Check { dir: PathBuf },
    /// Fetches the sources of all a workspace offers, so that `builder` needs no network. They stay where they are put.
    Vendor {
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Checks, tests and compiles the crate in a folder; with --registry also pushes its image.
    Build {
        dir: PathBuf,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[command(flatten)]
        push: Option<Push>,
        /// Writes the catalogue entry of the pushed image to this file.
        #[arg(long, requires = "registry")]
        catalogue: Option<PathBuf>,
    },
    /// A service that answers for one function.
    Serve {
        /// The function's program.
        program: PathBuf,
        #[arg(default_value_t = 8000)]
        port: u16,
        /// Where images may be fetched from, as https://store.example (repeatable).
        #[arg(long, env = "GLUE_IMAGES_FROM", value_delimiter = ',')]
        images_from: Vec<String>,
        /// The largest image, in MiB.
        #[arg(long, env = "GLUE_IMAGE_MAX_MIB", default_value_t = 64)]
        image_max_mib: usize,
        /// Ends when the container it is in lacks one of its walls.
        #[arg(long)]
        closed: bool,
    },
    /// A service that compiles and replays functions typed on a website.
    Builder {
        /// What `glue vendor` made of the workspace whose dependencies a function can use.
        #[arg(long)]
        vendor: PathBuf,
        /// A folder of its own for builds and programs.
        #[arg(long)]
        work: PathBuf,
        /// A file with the key it shares with the publisher.
        #[arg(long)]
        key_file: PathBuf,
        #[arg(default_value_t = 8000)]
        port: u16,
        /// Ends when the container it is in lacks one of its walls.
        #[arg(long)]
        closed: bool,
    },
    /// A service that pushes the programs of the builder as images.
    Publisher {
        #[command(flatten)]
        push: Push,
        /// A file with the key it shares with the builder.
        #[arg(long)]
        key_file: PathBuf,
        #[arg(default_value_t = 8000)]
        port: u16,
        /// Ends when the container it is in lacks one of its walls.
        #[arg(long)]
        closed: bool,
    },
}

fn registry(p: &Push) -> Result<Registry, String> {
    let read = |f: &PathBuf| {
        let of = |e: &str| format!("{}: {e}", f.display());
        let text = std::fs::read_to_string(f).map_err(|e| of(&e.to_string()))?;
        let pair = text.trim().split_once(':');
        let (user, password) = pair.ok_or_else(|| of("it must hold user:password"))?;
        Ok::<_, String>((user.to_string(), password.to_string()))
    };
    let auth = p.registry_auth_file.as_ref().map(read).transpose()?;
    let glue = std::fs::read(me()?).map_err(|e| e.to_string())?;
    Registry::new(&p.registry, &p.base, auth, p.plain_http, glue)
}

fn me() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| e.to_string())
}

async fn build(
    dir: &Path,
    root: &Path,
    push: Option<Push>,
    to: Option<PathBuf>,
) -> Result<(), String> {
    let c = check(dir, None)?;
    let tests = std::process::Command::new("cargo")
        .args(["test", "-p", &c.krate])
        .current_dir(root)
        .status();
    if !tests.map_err(|e| format!("cargo: {e}"))?.success() {
        return Err(format!("the tests of {} fail", c.krate));
    }
    let sources = tempfile::tempdir().map_err(|e| e.to_string())?;
    vendor(root, Some(&c.dependencies), sources.path())?;
    let compiler = Compiler::new(&me()?, sources.path()).await?;
    let job = tempfile::tempdir().map_err(|e| e.to_string())?;
    let built = compiler
        .build(dir, job.path(), None, |s| {
            if let Said::Line(l) = s {
                eprintln!("{l}");
            }
        })
        .await?;
    println!("{}@{} {}", c.name, c.version, built.fingerprint);
    let Some(push) = push else {
        return Ok(());
    };
    let program = std::fs::read(&built.program).map_err(|e| e.to_string())?;
    let facts = Facts {
        signature: built.signature,
        fingerprint: built.fingerprint,
        lock: built.lock,
        compiler: built.compiler,
        sha256: built.sha256,
        at: now(),
    };
    let image = registry(&push)?.push(&facts, &program).await;
    let image = image.map_err(|e| e.to_string())?;
    println!("{image}");
    match to {
        Some(f) => std::fs::write(&f, catalogue(&facts, &image))
            .map_err(|e| format!("{}: {e}", f.display())),
        None => Ok(()),
    }
}

async fn run(c: Command) -> Result<(), String> {
    match c {
        Command::New { name, root } => scaffold::new(&root, &name),
        Command::Sync { root } => scaffold::sync(&root),
        Command::Check { dir } => {
            let c = check(&dir, None)?;
            println!("{}@{} keeps the rules", c.name, c.version);
            Ok(())
        }
        Command::Vendor { workspace, out } => vendor(&workspace, None, &out),
        Command::Build {
            dir,
            root,
            push,
            catalogue,
        } => build(&dir, &root, push, catalogue).await,
        Command::Serve {
            program,
            port,
            images_from,
            image_max_mib,
            closed,
        } => {
            if closed {
                closed::check()?;
            }
            let images = Images::new(&images_from, image_max_mib << 20)?;
            let s = Service::new(&me()?, &program, images, CALL_TIME).await?;
            // a function that takes images fetches them
            if closed && !s.takes_an_image() {
                closed::no_way_out()?;
            }
            listen(s.router(), port).await
        }
        Command::Builder {
            vendor,
            work,
            key_file,
            port,
            closed,
        } => {
            if closed {
                closed::check()?;
                closed::no_way_out()?;
            }
            let compiler = Compiler::new(&me()?, &vendor).await?;
            let b = Builder::new(compiler, &work, Key::read(&key_file)?)?;
            listen(b.router(), port).await
        }
        Command::Publisher {
            push,
            key_file,
            port,
            closed,
        } => {
            if closed {
                closed::check()?;
            }
            let p = Publisher {
                registry: registry(&push)?,
                key: Key::read(&key_file)?,
            };
            listen(router(p), port).await
        }
    }
}

fn main() {
    // `glue walls ...`, for the builder's own use, comes before anything else: a process that has threads can't close itself
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match (args.split_first(), std::env::var(CALLED)) {
        (Some((c, rest)), _) if c == "walls" => Err(walled::inside(rest)),
        (_, Ok(places)) => Err(rustc::inside(&args, &places)),
        _ => {
            let cli = Cli::parse();
            archaic_glue_cli::init::split();
            let rt = tokio::runtime::Runtime::new().expect("a runtime");
            rt.block_on(run(cli.command))
        }
    };
    if let Err(e) = done {
        eprintln!("glue: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_pushes_only_when_it_is_told_where() {
        let push = |more: &[&str]| {
            let all = ["glue", "build", "glue/x"].iter().chain(more);
            match Cli::try_parse_from(all).map(|c| c.command) {
                Ok(Command::Build { push, .. }) => Ok(push.map(|p| p.registry)),
                Ok(_) => unreachable!(),
                Err(e) => Err(e.to_string()),
            }
        };
        assert_eq!(push(&[]), Ok(None));
        let to = "registry.example/archaic";
        assert_eq!(push(&["--registry", to]), Ok(Some(to.into())));
        for alone in [&["--plain-http"][..], &["--catalogue", "c.yaml"]] {
            assert!(push(alone).unwrap_err().contains("--registry"), "{alone:?}");
        }
        let publisher = Cli::try_parse_from(["glue", "publisher", "--key-file", "k"]);
        assert!(publisher.err().unwrap().to_string().contains("registry"));
    }
}
