//! The service of one function, and what the function can do in it. This test is its own program (`harness = false`): asked for `signature`, `openapi` or
//! `call` it is the function's.
use archaic_glue::{Function, GlueError};
use archaic_glue_cli::program::{NoAnswer, Program};
use archaic_glue_cli::serve::{Images, Service};
use archaic_glue_cli::walled::Stop;
use archaic_ports::{ImageRef, Inline};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

archaic_glue::params!();

/// Does what `blob` says and tells how it went.
#[archaic_glue::function(name = "probe")]
fn probe(blob: Inline, image: Option<ImageRef>, params: &Params) -> Result<Value, GlueError> {
    if let Some(i) = image.filter(|_| blob.bytes().is_empty()) {
        let sum: u64 = i
            .bytes()
            .map_err(GlueError::failed)?
            .iter()
            .map(|b| u64::from(*b))
            .sum();
        return Ok(json!([sum, attempt("socket")]));
    }
    let what = String::from_utf8_lossy(blob.bytes()).into_owned();
    Ok(match what.as_str() {
        "count" => {
            static CALLS: AtomicU64 = AtomicU64::new(0);
            json!(CALLS.fetch_add(1, Ordering::SeqCst))
        }
        "floats" => json!([params.factor, 0.1 + 0.2]),
        "deep" => (0..200).fold(json!(1), |v, _| json!([v])),
        what => json!(attempt(what)),
    })
}

/// Code that runs before `main`, as anybody can write it.
static BEFORE: AtomicU8 = AtomicU8::new(0);
extern "C" fn before_main() {
    let out =
        std::fs::read("/etc/passwd").is_ok() || std::net::UdpSocket::bind("127.0.0.1:0").is_ok();
    BEFORE.store(1 + u8::from(out), Ordering::SeqCst);
}
#[used]
#[unsafe(link_section = ".init_array")]
static CTOR: extern "C" fn() = before_main;

/// One way out, and how it ended.
fn attempt(what: &str) -> String {
    let said = |r: std::io::Result<String>| r.unwrap_or_else(|e| format!("no: {:?}", e.kind()));
    let (what, arg) = what.split_once(' ').unwrap_or((what, ""));
    let os = |r: i64| match r {
        -1 => Err(std::io::Error::last_os_error()),
        r => Ok(r.to_string()),
    };
    said(match what {
        "read" => std::fs::read_to_string(arg),
        "write" => std::fs::write(arg, "x").map(|()| "written".into()),
        "list" => std::fs::read_dir(arg).map(|_| "listed".into()),
        "socket" => std::net::UdpSocket::bind("127.0.0.1:0").map(|_| "bound".into()),
        "connect" => std::net::TcpStream::connect(arg).map(|_| "connected".into()),
        "unix" => std::os::unix::net::UnixDatagram::unbound().map(|_| "made".into()),
        "start" => {
            let mut c = std::process::Command::new(arg);
            c.stdin(std::process::Stdio::inherit());
            c.status().map(|_| "started".into())
        }
        "kill" => os(unsafe { libc::kill(arg.parse().unwrap(), libc::SIGTERM) }.into()),
        "limit" => {
            let none = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 1,
            };
            os(unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) }.into())
        }
        // any call by its number, also one that no kernel has yet
        "call" => os(unsafe { libc::syscall(arg.parse().unwrap(), 0, 0, 0, 0, 0, 0) }),
        "core" => {
            let mut l = libc::rlimit {
                rlim_cur: 7,
                rlim_max: 7,
            };
            unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut l) };
            Ok(format!("{} {}", l.rlim_cur, l.rlim_max))
        }
        "open" => {
            let open = |fd: &i32| unsafe { libc::fcntl(*fd, libc::F_GETFD) } != -1;
            Ok(format!("{:?}", (0..4096).filter(open).collect::<Vec<_>>()))
        }
        "environment" => Ok(format!(
            "{:?} {:?}",
            std::env::vars().count(),
            std::env::args().count()
        )),
        "before" => {
            Ok(["not run", "no: closed", "open"][BEFORE.load(Ordering::SeqCst) as usize].into())
        }
        "memory" => match Vec::<u8>::new().try_reserve_exact(8 << 30) {
            Ok(()) => Ok("reserved".into()),
            Err(_) => Err(std::io::ErrorKind::OutOfMemory.into()),
        },
        "print" => {
            println!("{{\"out\": \"what it prints is no answer\"}}");
            eprintln!("a page's words");
            Ok("printed".into())
        }
        // after the answer, when the program ends
        "after" => {
            AFTER.store(arg.parse().unwrap(), Ordering::SeqCst);
            os(unsafe { libc::atexit(say_more) }.into())
        }
        "hold" => {
            let v = vec![7u8; arg.parse::<usize>().unwrap() << 20];
            std::thread::sleep(Duration::from_millis(500));
            Ok(format!("held {}", v[v.len() / 2]))
        }
        "flood" => loop {
            println!("{}", "x".repeat(4096));
        },
        "endless" => loop {
            std::hint::spin_loop();
        },
        "abort" => {
            eprintln!("a page's words");
            std::process::abort()
        }
        // memory that moves when it grows
        "grow" => {
            let mut v = vec![1u8; 32 << 20];
            v.resize(200 << 20, 2);
            Ok(format!("{} {}", v[0], v[v.len() - 1]))
        }
        "yield" => {
            std::thread::yield_now();
            Ok(format!(
                "{:?}",
                Instant::now().elapsed() < Duration::from_secs(1)
            ))
        }
        "thread" => std::thread::Builder::new()
            .spawn(|| "ran".to_string())
            .map(|t| t.join().unwrap()),
        _ => Ok("?".into()),
    })
}

const MORE: [&[u8]; 6] = [
    b"{\"out\": \"a second answer\"}\n",
    b"\xff\xfe\n",
    b"{\"out\": \"\xff\"}\n",
    b"{\"out\": 1} and more\n",
    b"{\"error\": \"params\", \"field\": \"/x\", \"message\": \"m\"}\n",
    b"{\"out\": 1, \"more\": 2}\n",
];
static AFTER: AtomicU8 = AtomicU8::new(0);
extern "C" fn say_more() {
    let more = MORE[AFTER.load(Ordering::SeqCst) as usize];
    unsafe { libc::write(1, more.as_ptr().cast(), more.len()) };
}

fn glue() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_glue"))
}

fn me() -> PathBuf {
    std::env::current_exe().unwrap()
}

async fn serve_for(time: Duration) -> String {
    let images = Images::new(&["https://store.example".into()], 64 << 20).unwrap();
    let s = Service::new(glue(), &me(), images, time).await.unwrap();
    listen(s.router()).await
}

async fn listen(app: axum::Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    url
}

const HALF: &str = r#"{"factor": 0.5}"#;

fn blob(what: &str) -> Value {
    json!({"blob": STANDARD.encode(what)})
}

async fn post(url: &str, params: Option<&str>, body: String) -> (u16, Value) {
    let c = reqwest::Client::new().post(format!("{url}/run"));
    let c = match params {
        Some(p) => c.header(
            "X-Params",
            reqwest::header::HeaderValue::from_bytes(p.as_bytes()).unwrap(),
        ),
        None => c,
    };
    let r = c.header("X-Page-Id", "p").body(body).send().await.unwrap();
    let status = r.status().as_u16();
    (
        status,
        serde_json::from_str(&r.text().await.unwrap()).unwrap(),
    )
}

async fn try_it(url: &str, what: &str) -> Value {
    post(url, Some(HALF), blob(what).to_string()).await.1
}

async fn it_answers_as_the_function_does(url: &str) {
    let f = ProbeFunction::ENTRY;
    let own = (f.call_json)(blob("floats").to_string().as_bytes(), HALF.as_bytes());
    let own: Value = serde_json::from_slice(&own.unwrap()).unwrap();
    assert_eq!(
        post(url, Some(HALF), blob("floats").to_string()).await,
        (200, own.clone())
    );
    assert_eq!(own, json!({"out": [0.5, 0.1 + 0.2]}));
    let c = reqwest::Client::new();
    let get = async |p: &str| {
        c.get(format!("{url}/{p}"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    assert_eq!(
        get("health").await,
        json!({"function": "probe", "version": env!("CARGO_PKG_VERSION"), "fingerprint": "unknown"})
    );
    assert_eq!(get("openapi.json").await, (f.openapi)());
}

async fn errors_have_their_status_and_field(url: &str) {
    let ask = async |params, body: String| {
        let (status, e) = post(url, params, body).await;
        (
            status,
            e["error"].as_str().unwrap().to_string(),
            e["field"].as_str().unwrap_or_default().to_string(),
        )
    };
    let is = |s: u16, e: &str, f: &str| (s, e.to_string(), f.to_string());
    assert_eq!(
        ask(Some(r#"{"factor": 2}"#), blob("").to_string()).await,
        is(422, "params", "/factor")
    );
    assert_eq!(
        ask(None, blob("").to_string()).await,
        is(422, "params", "/")
    );
    // params may hold more than ASCII
    let e = post(url, Some(r#"{"factor": "año"}"#), blob("").to_string())
        .await
        .1;
    assert!(e["message"].as_str().unwrap().contains("año"), "{e}");
    assert_eq!(ask(Some(HALF), "{".into()).await, is(422, "input", "/"));
    assert_eq!(
        ask(Some(HALF), "{}".into()).await,
        is(422, "input", "/blob")
    );
    assert_eq!(
        ask(Some(HALF), " ".repeat(2 << 20)).await,
        is(413, "too_large", "")
    );
    assert_eq!(
        ask(Some(HALF), blob(&"x".repeat(65_537)).to_string()).await,
        is(422, "input", "/blob")
    );
    // nested deeper than any reader takes
    let (status, e) = post(url, Some(HALF), blob("deep").to_string()).await;
    assert_eq!((status, &e["error"]), (500, &json!("failed")));
}

async fn a_call_is_closed(url: &str) {
    let mine = std::process::id();
    let outside = std::env::temp_dir().join(format!("glue-out-{mine}"));
    for way in [
        "read /etc/passwd".into(),
        "read /proc/self/environ".into(),
        format!("read /proc/{mine}/environ"),
        "list /".into(),
        format!("write {}", outside.display()),
        "socket".into(),
        "connect 127.0.0.1:22".into(),
        "unix".into(),
        "start /bin/true".into(),
        format!("kill {mine}"),
        "limit".into(),
        "memory".into(),
        "before".into(),
    ] {
        let v = try_it(url, &way).await;
        assert!(
            v["out"].as_str().is_some_and(|s| s.starts_with("no: ")),
            "{way}: {v}"
        );
    }
    assert!(!outside.exists());
    let numbers = [
        libc::SYS_memfd_create,
        libc::SYS_shmget,
        libc::SYS_keyctl,
        libc::SYS_io_uring_setup,
        libc::SYS_pidfd_open,
        libc::SYS_bpf,
        libc::SYS_pipe2,
        libc::SYS_dup,
        libc::SYS_fork,
        libc::SYS_prctl,
        libc::SYS_seccomp,
        libc::SYS_sched_setaffinity,
        libc::SYS_sched_setscheduler,
        libc::SYS_sched_setparam,
        libc::SYS_sched_setattr,
        libc::SYS_ioprio_set,
        libc::SYS_socketpair,
        libc::SYS_ioctl,
        libc::SYS_statx,
        libc::SYS_readlink,
        libc::SYS_getcwd,
        libc::SYS_getuid,
        libc::SYS_uname,
        // `socket` by its second number, and what comes with the kernels to come
        0x4000_0029,
        470,
        700,
    ];
    for n in numbers {
        let v = try_it(url, &format!("call {n}")).await;
        assert_eq!(v["out"], "no: PermissionDenied", "{n}: {v}");
    }
    for (what, is) in [
        // stdin, stdout, stderr, and nothing of the service
        ("open", json!("[0, 1, 2]")),
        ("environment", json!("0 2")),
        ("thread", json!("ran")),
        ("grow", json!("1 2")),
        ("yield", json!("true")),
        ("print", json!("printed")),
    ] {
        assert_eq!(try_it(url, what).await["out"], is, "{what}");
    }
    // nothing stays from one call to the next
    for _ in 0..3 {
        assert_eq!(try_it(url, "count").await["out"], 0);
    }
}

/// What it says is its own word: the last line counts, and anything but one output is an error and nothing worse.
async fn an_answer_is_read_as_anybodys(url: &str) {
    assert_eq!(
        try_it(url, "after 0").await,
        json!({"out": "a second answer"})
    );
    for n in 1..MORE.len() {
        let (status, e) = post(url, Some(HALF), blob(&format!("after {n}")).to_string()).await;
        assert_eq!((status, &e["error"]), (500, &json!("failed")), "{n}: {e}");
    }
    assert_eq!(try_it(url, "count").await["out"], 0);
}

/// The images of a service come from a store of its own here.
async fn with_a_store() -> Service {
    let store = axum::Router::new().route("/a", axum::routing::get(async || vec![1u8; 64 << 20]));
    let store = listen(store).await;
    let images = Images::new(&["https://store.example".into()], 64 << 20).unwrap();
    let images = images.really_at("https://store.example", &store);
    Service::new(glue(), &me(), images, Duration::from_secs(60))
        .await
        .unwrap()
}

/// All calls at their limit at once, each with a large image, and more that wait: in the memory the service says it needs, and none is lost.
/// Run by `calls_at_their_limit_fit_the_container` inside that limit.
async fn at_the_limit() {
    let url = &listen(with_a_store().await.router()).await;
    let hold = |mib: usize| {
        let body = json!({"blob": STANDARD.encode(format!("hold {mib}")), "image": {"uri": "https://store.example/a"}});
        post(url, Some(HALF), body.to_string())
    };
    for (status, v) in futures::future::join_all((0..5).map(|_| hold(1700))).await {
        assert_eq!((status, &v["out"]), (200, &json!("held 7")), "{v}");
    }
    // one that wants more than a call may use ends alone
    let (status, e) = hold(2100).await;
    assert_eq!((status, &e["error"]), (500, &json!("failed")));
    // two run and sixteen wait; any more is told so at once
    let all = futures::future::join_all((0..30).map(|_| hold(1))).await;
    let of = |s: u16| all.iter().filter(|(status, _)| *status == s).count();
    assert!(
        of(200) >= 18 && of(200) + of(503) == 30,
        "{} {}",
        of(200),
        of(503)
    );
    assert!(
        all.iter()
            .filter(|(s, _)| *s == 503)
            .all(|(_, e)| e["error"] == "busy")
    );
    println!("at the limit: ok");
}

async fn calls_at_their_limit_fit_the_container() {
    let program = Program {
        glue: glue(),
        path: &me(),
        time: Duration::from_secs(10),
        memory_mib: 512,
    };
    let mib = program.signature().await.unwrap().container_mib();
    assert_eq!(mib, 2 * (2048 + 3 * 64) + 256);
    let scope = |max: u64| {
        let mut c = std::process::Command::new("systemd-run");
        c.args([
            "--user",
            "--scope",
            "-q",
            "-p",
            "MemorySwapMax=0",
            "-p",
            &format!("MemoryMax={max}M"),
        ]);
        c
    };
    if !scope(64).arg("true").status().is_ok_and(|s| s.success()) {
        return eprintln!("SKIPPED: no systemd-run here to set a limit on memory");
    }
    let out = scope(mib).arg(me()).arg("at-the-limit").output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("at the limit: ok"),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// On a kernel that has no Landlock nothing starts, and it says why.
async fn without_walls_nothing_starts() {
    let started = |args: &[&str]| {
        let mut c = std::process::Command::new(me());
        let out = c
            .arg("no-landlock")
            .arg(glue())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        String::from_utf8(out.stderr).unwrap()
    };
    let why = "the walls can't be put up (Landlock, Linux 6.2 or newer)";
    let said = started(&["serve", me().to_str().unwrap(), "0"]);
    assert!(said.contains(why), "{said}");
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("Cargo.toml"), "[workspace.dependencies]\n").unwrap();
    std::fs::write(t.path().join("key"), "k".repeat(32)).unwrap();
    let at = |p: &str| t.path().join(p).display().to_string();
    let said = started(&[
        "builder",
        "--vendor",
        &at(""),
        "--work",
        &at("work"),
        "--key-file",
        &at("key"),
        "0",
    ]);
    assert!(said.contains(why), "{said}");
}

/// Becomes the program after making the kernel one that has never heard of Landlock.
fn no_landlock(args: &[String]) -> ! {
    use std::os::unix::process::CommandExt;
    let rules = [
        libc::SYS_landlock_create_ruleset,
        libc::SYS_landlock_add_rule,
        libc::SYS_landlock_restrict_self,
    ];
    let f = seccompiler::SeccompFilter::new(
        rules.map(|n| (n, vec![])).into(),
        seccompiler::SeccompAction::Allow,
        seccompiler::SeccompAction::Errno(libc::ENOSYS as u32),
        std::env::consts::ARCH.try_into().unwrap(),
    );
    let f: seccompiler::BpfProgram = f.unwrap().try_into().unwrap();
    seccompiler::apply_filter(&f).unwrap();
    panic!(
        "{}",
        std::process::Command::new(&args[0]).args(&args[1..]).exec()
    );
}

async fn a_call_that_ends_badly_says_so_and_nothing_else() {
    let url = serve_for(Duration::from_secs(3)).await;
    let start = Instant::now();
    for (what, why) in [
        ("endless", "timeout"),
        ("flood", "too much output"),
        ("abort", "signal: "),
    ] {
        let (status, e) = post(&url, Some(HALF), blob(what).to_string()).await;
        assert_eq!((status, &e["error"]), (500, &json!("failed")));
        let e = e["message"].as_str().unwrap();
        assert!(e.contains(why) && !e.contains("words"), "{what}: {e}");
    }
    assert!(start.elapsed() < Duration::from_secs(20));
    // the service goes on
    assert_eq!(try_it(&url, "count").await["out"], 0);
}

/// The kernel says of each process that ends by a signal whether its memory was dumped, also when a helper took the dump. Here that helper would run outside.
async fn a_crash_leaves_nothing_behind() {
    let program = Program {
        glue: glue(),
        path: &me(),
        time: Duration::from_secs(10),
        memory_mib: 2048,
    };
    let ask = async |what: &str| {
        let inputs = blob(what).to_string();
        program
            .ask(
                "call",
                archaic_glue::pack(inputs.as_bytes(), HALF.as_bytes(), &[]),
            )
            .await
    };
    assert_eq!(ask("core").await, Ok((true, json!({"out": "1 1"}))));
    match ask("abort").await {
        Err(NoAnswer::Ended(how, said)) => {
            assert!(
                how.contains("signal: ") && !how.contains("core dumped"),
                "{how}"
            );
            assert_eq!(said, "a page's words");
        }
        r => panic!("{r:?}"),
    }
    assert_eq!(
        ask("flood").await,
        Err(NoAnswer::Stopped(Stop::TooMuchOutput))
    );
}

/// The service fetches it, the function gets bytes and has no socket.
async fn an_image_is_fetched_from_where_it_may_be(url: &str) {
    let store = axum::Router::new()
        .route("/a.jpg", axum::routing::get(async || vec![1u8, 2, 3]))
        .route(
            "/large",
            axum::routing::get(async || vec![0u8; (1 << 20) + 1]),
        )
        .route(
            "/away",
            axum::routing::get(async || axum::response::Redirect::temporary("/a.jpg")),
        );
    let store = listen(store).await;
    let images = Images::new(std::slice::from_ref(&store), 1 << 20).unwrap();
    let at = |p: &str| format!("{store}/{p}");
    assert_eq!(images.fetch(&at("a.jpg"), None).await, Ok(vec![1, 2, 3]));
    let sum = "039058c6f2c0cb492c533b0a4d14ef77cc0f78abccced5287d84a1a2011cfb81";
    assert!(images.fetch(&at("a.jpg"), Some(sum)).await.is_ok());
    assert!(
        images
            .fetch(&at("a.jpg"), Some("00"))
            .await
            .unwrap_err()
            .contains("another image")
    );
    assert!(
        images
            .fetch(&at("large"), None)
            .await
            .unwrap_err()
            .contains("too large")
    );
    assert!(
        images
            .fetch(&at("away"), None)
            .await
            .unwrap_err()
            .contains("can't be fetched")
    );
    for other in [
        "http://169.254.169.254/latest",
        "https://store.example/a",
        "file:///etc/passwd",
        "http://127.0.0.1:1/a.jpg",
    ] {
        assert!(
            images
                .fetch(other, None)
                .await
                .unwrap_err()
                .contains("not fetched from there"),
            "{other}"
        );
    }
    assert!(Images::new(&["https://store.example/path".into()], 1).is_err());

    let link = |v: Value| json!({"blob": "", "image": v}).to_string();
    let (status, e) = post(url, Some(HALF), link(json!({"uri": "https://127.0.0.1/a"}))).await;
    assert_eq!((status, &e["field"]), (422, &json!("/image/uri")));
    // bytes from a caller are refused by the type itself
    let sent = link(json!({"uri": "https://store.example/a", "bytes": "AAAA"}));
    let own = ProbeFunction::ENTRY;
    let e = (own.call_json)(sent.as_bytes(), HALF.as_bytes()).unwrap_err();
    assert!(
        e.to_string()
            .starts_with("input /image: an image is sent as a link"),
        "{e}"
    );
    let program = Program {
        glue: glue(),
        path: &me(),
        time: Duration::from_secs(10),
        memory_mib: 2048,
    };
    let inputs = link(json!({"uri": "https://store.example/a"}));
    let stdin = archaic_glue::pack(
        inputs.as_bytes(),
        HALF.as_bytes(),
        &[("https://store.example/a".into(), vec![1, 2, 3])],
    );
    assert_eq!(
        program.ask("call", stdin).await,
        Ok((true, json!({"out": [6, "no: PermissionDenied"]})))
    );
}

/// Printed with `--nocapture`-like openness: this test has no harness.
async fn what_a_call_costs(url: &str) {
    let one = async || {
        let start = Instant::now();
        try_it(url, "count").await;
        start.elapsed()
    };
    let mut alone = vec![];
    for _ in 0..50 {
        alone.push(one().await);
    }
    let start = Instant::now();
    let all = futures::future::join_all((0..160).map(|n| async move {
        tokio::time::sleep(Duration::from_micros(n)).await;
        try_it(url, "count").await
    }));
    all.await;
    let many = start.elapsed();
    alone.sort();
    println!(
        "  one at a time: p50 {:?}, p95 {:?}; 160 calls at once: {many:?}",
        alone[25], alone[47]
    );
    assert!(alone[25] < Duration::from_millis(500));
}

fn main() {
    if std::env::args().len() == 2
        && ["signature", "openapi", "call"].contains(&std::env::args().nth(1).unwrap().as_str())
    {
        return archaic_glue::program::<ProbeFunction>();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "no-landlock") {
        no_landlock(&args[1..]);
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    if args.first().is_some_and(|a| a == "at-the-limit") {
        return rt.block_on(at_the_limit());
    }
    macro_rules! all {
        ($($t:ident($($a:expr)?))*) => { $( println!("test {} ...", stringify!($t)); $t($($a)?).await; )* };
    }
    rt.block_on(async {
        let url = &serve_for(Duration::from_secs(30)).await;
        all! {
            it_answers_as_the_function_does(url)
            errors_have_their_status_and_field(url)
            a_call_is_closed(url)
            an_answer_is_read_as_anybodys(url)
            calls_at_their_limit_fit_the_container()
            without_walls_nothing_starts()
            a_call_that_ends_badly_says_so_and_nothing_else()
            a_crash_leaves_nothing_behind()
            an_image_is_fetched_from_where_it_may_be(url)
            what_a_call_costs(url)
        }
    });
    println!("test result: ok. 10 passed; 0 failed; 0 ignored");
}
