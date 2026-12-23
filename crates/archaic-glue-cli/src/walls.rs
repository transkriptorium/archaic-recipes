//! Walls around a process that runs code people typed. The process closes itself, before it has a second thread, and nothing it starts later gets out:
//! files by Landlock, sockets and other processes by seccomp, memory, file size and number of processes by limits. A container around it is a second wall
//! and not a reason to leave this one out.
use landlock::{
    ABI, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreatedAttr,
    path_beneath_rules,
};
use rustix::process::{Resource, Rlimit, setrlimit};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, apply_filter,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// What stays possible inside.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Walls {
    /// Files and folders that can be read, and programs in them started. One that does not exist is left out.
    pub read: Vec<PathBuf>,
    /// Folders in which everything can be done.
    pub write: Vec<PathBuf>,
    /// How many more processes and threads there may be than this user has now. That is for the compiler. Without it no process at all can be started, only
    /// threads, and nothing is open but what a function needs.
    pub processes: Option<u64>,
    /// Address space of each process, in bytes.
    pub memory: u64,
    /// The largest file, in bytes.
    pub file: u64,
}

/// The files a program needs to start: the C library and what loads it.
pub const LIBRARIES: [&str; 5] = [
    "/lib",
    "/lib64",
    "/usr/lib",
    "/usr/lib64",
    "/etc/ld.so.cache",
];

fn err(what: &str) -> impl Fn(String) -> String {
    move |e| format!("the walls can't be put up ({what}): {e}")
}

/// Puts up the walls around this process, for good. An error leaves it half closed: end it.
pub fn close(w: &Walls) -> Result<(), String> {
    let status = std::fs::read_to_string("/proc/self/status")
        .map_err(|e| err("/proc/self/status")(e.to_string()))?;
    if !status.lines().any(|l| l == "Threads:\t1") {
        return Err(err("threads")(
            "another thread runs and would stay outside".into(),
        ));
    }
    if rustix::process::geteuid().is_root() {
        return Err(err("user")("root is above the limits".into()));
    }
    limits(w).map_err(|e| err("limits")(e.to_string()))?;
    narrow(&w.read, &w.write)?;
    calls(w).map_err(|e| err("seccomp")(e.to_string()))
}

fn limits(w: &Walls) -> std::io::Result<()> {
    let set = |what, n| {
        let limit = Rlimit {
            current: Some(n),
            maximum: Some(n),
        };
        setrlimit(what, limit)
    };
    if let Some(n) = w.processes {
        set(Resource::Nproc, mine()? + n)?;
    }
    // with 0 the kernel still dumps when a helper takes the dumps, which then writes the memory of a page outside; with exactly 1 it never does (core(5),
    // fs/coredump.c)
    set(Resource::Core, 1)?;
    set(Resource::Fsize, w.file)?;
    set(Resource::As, w.memory)?;
    Ok(())
}

/// The threads this user has now; the kernel's limit counts them all together.
fn mine() -> std::io::Result<u64> {
    let uid = rustix::process::getuid().as_raw().to_string();
    let mut n = 0;
    for p in std::fs::read_dir("/proc")?.flatten() {
        let Ok(s) = std::fs::read_to_string(p.path().join("status")) else {
            continue; // no process, or one that has just ended
        };
        let field = |k: &str| {
            s.lines()
                .find_map(|l| l.strip_prefix(k)?.split_whitespace().next())
        };
        if field("Uid:") == Some(&uid) {
            n += field("Threads:").and_then(|t| t.parse().ok()).unwrap_or(1);
        }
    }
    Ok(n)
}

/// Only the walls for files, on top of those that are up: what is not in both lists is out of reach.
pub fn narrow(read: &[PathBuf], write: &[PathBuf]) -> Result<(), String> {
    files(read, write).map_err(|e| err("Landlock, Linux 6.2 or newer")(e.to_string()))
}

fn files(read: &[PathBuf], write: &[PathBuf]) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(p) = write.iter().find(|p| !p.exists()) {
        return Err(format!("{} does not exist", p.display()).into());
    }
    let abi = ABI::V3;
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(abi))?
        .create()?
        .add_rules(path_beneath_rules(read, AccessFs::from_read(abi)))?
        .add_rules(path_beneath_rules(write, AccessFs::from_all(abi)))?
        .restrict_self()?;
    Ok(())
}

/// Calls that are refused to the compiler whatever their arguments are: to the network, to its own limits, to other processes of this user (the one that watches this one is among them), to the kernel's
/// larger doors, and to memory that no limit counts.
const NEVER: &[libc::c_long] = &[
    libc::SYS_socket,
    libc::SYS_setrlimit,
    libc::SYS_kill,
    libc::SYS_tkill,
    libc::SYS_rt_sigqueueinfo,
    libc::SYS_rt_tgsigqueueinfo,
    libc::SYS_pidfd_open,
    libc::SYS_pidfd_send_signal,
    libc::SYS_pidfd_getfd,
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_process_madvise,
    libc::SYS_setpriority,
    libc::SYS_sched_setaffinity,
    libc::SYS_sched_setscheduler,
    libc::SYS_sched_setparam,
    libc::SYS_sched_setattr,
    libc::SYS_ioprio_set,
    libc::SYS_setpgid,
    libc::SYS_setsid,
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_unshare,
    libc::SYS_setns,
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_open_tree,
    libc::SYS_move_mount,
    libc::SYS_fsopen,
    libc::SYS_fsconfig,
    libc::SYS_fsmount,
    libc::SYS_pivot_root,
    libc::SYS_chroot,
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_memfd_create,
    libc::SYS_memfd_secret,
    libc::SYS_shmget,
    libc::SYS_msgget,
    libc::SYS_mq_open,
];

type Rules = BTreeMap<i64, Vec<SeccompRule>>;

fn no(errno: libc::c_int) -> SeccompAction {
    SeccompAction::Errno(errno as u32)
}

/// `listed` for a call that is in `rules`, `others` for any other.
fn filter(
    rules: Rules,
    listed: SeccompAction,
    others: SeccompAction,
) -> Result<(), Box<dyn std::error::Error>> {
    let arch = std::env::consts::ARCH.try_into()?;
    let f: BpfProgram = SeccompFilter::new(rules, others, listed, arch)?.try_into()?;
    Ok(apply_filter(&f)?)
}

fn calls(w: &Walls) -> Result<(), Box<dyn std::error::Error>> {
    // its flags are in memory, where no filter sees them: "not known" makes the C library use `clone`. Of two filters the one that refuses counts
    let clone3 = [(libc::SYS_clone3, vec![])].into();
    filter(clone3, no(libc::ENOSYS), SeccompAction::Allow)?;
    match w.processes {
        None => filter(needed()?, SeccompAction::Allow, no(libc::EPERM)),
        Some(_) => filter(dangerous()?, no(libc::EPERM), SeccompAction::Allow),
    }
}

/// All that a function's program may ask of the kernel; anything else is refused, also what no kernel has yet. Each entry was seen when the tests' functions
/// ran (`strace`), or has its reason beside it. What `std` does without one is an error the function gets, "permission denied".
const NEEDED: &[libc::c_long] = &[
    // once by the walls themselves, to become the program; again it could only start that same one, behind the same walls
    libc::SYS_execve,
    // the libraries it is linked with; the walls for files say which
    libc::SYS_openat,
    libc::SYS_fstat,
    // unseen: what `fstat` is in the C library of other systems than the one this was traced on
    libc::SYS_newfstatat,
    libc::SYS_pread64,
    // its three pipes
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_close,
    // memory
    libc::SYS_mmap,
    libc::SYS_mprotect,
    libc::SYS_munmap,
    libc::SYS_mremap,
    libc::SYS_madvise,
    libc::SYS_brk,
    // threads. The filter before this one answers `clone3`
    libc::SYS_clone3,
    libc::SYS_futex,
    libc::SYS_set_robust_list,
    libc::SYS_set_tid_address,
    libc::SYS_rseq,
    libc::SYS_gettid,
    libc::SYS_getpid,
    libc::SYS_sched_yield,
    libc::SYS_sched_getaffinity,
    // what a program does about its own signals, a stack that is full for example
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_sigaltstack,
    libc::SYS_clock_nanosleep,
    // unseen: the kernel's own way to go on with a sleep that was interrupted
    libc::SYS_restart_syscall,
    // unseen: the time comes without a call, but not on every machine
    libc::SYS_clock_gettime,
    libc::SYS_getrandom,
    libc::SYS_exit,
    libc::SYS_exit_group,
];

#[cfg(target_arch = "x86_64")]
const NEEDED_HERE: &[libc::c_long] = &[libc::SYS_access, libc::SYS_poll, libc::SYS_arch_prctl];
/// The same under the names other machines have for it; not traced there.
#[cfg(not(target_arch = "x86_64"))]
const NEEDED_HERE: &[libc::c_long] = &[libc::SYS_faccessat, libc::SYS_ppoll];

const NEW_WORLDS: libc::c_int = libc::CLONE_NEWUSER
    | libc::CLONE_NEWNS
    | libc::CLONE_NEWPID
    | libc::CLONE_NEWNET
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWUTS
    | libc::CLONE_NEWCGROUP;

fn needed() -> Result<Rules, seccompiler::BackendError> {
    use SeccompCmpArgLen::{Dword, Qword};
    let is = |arg, len, op, value| SeccompCondition::new(arg, len, op, value);
    let mut rules: Rules = NEEDED
        .iter()
        .chain(NEEDED_HERE)
        .map(|n| (*n, vec![]))
        .collect();
    // a thread, and no process
    let thread = u64::from(libc::CLONE_THREAD as u32);
    let mask = SeccompCmpOp::MaskedEq(thread | u64::from(NEW_WORLDS as u32));
    let thread = SeccompRule::new(vec![is(0, Qword, mask, thread)?])?;
    rules.insert(libc::SYS_clone, vec![thread]);
    // reads its own limits
    let own = vec![
        is(0, Dword, SeccompCmpOp::Eq, 0)?,
        is(2, Qword, SeccompCmpOp::Eq, 0)?,
    ];
    rules.insert(libc::SYS_prlimit64, vec![SeccompRule::new(own)?]);
    // asks how a file number stands, and makes none
    let ask =
        |what: libc::c_int| SeccompRule::new(vec![is(1, Dword, SeccompCmpOp::Eq, what as u64)?]);
    rules.insert(
        libc::SYS_fcntl,
        vec![ask(libc::F_GETFD)?, ask(libc::F_GETFL)?],
    );
    Ok(rules)
}

/// What the compiler and the linker may not do; they need too much for a list of what they may.
fn dangerous() -> Result<Rules, seccompiler::BackendError> {
    use SeccompCmpArgLen::{Dword, Qword};
    let when = |arg, len, op, value| -> Result<_, seccompiler::BackendError> {
        SeccompRule::new(vec![SeccompCondition::new(arg, len, op, value)?])
    };
    let mut rules: Rules = NEVER.iter().map(|n| (*n, vec![])).collect();
    // a thread wakes another of its process with SIGUSR1 (cargo and rustc do); any other signal could end the process that watches this one
    let usr1 = libc::SIGUSR1 as u64;
    rules.insert(
        libc::SYS_tgkill,
        vec![when(2, Dword, SeccompCmpOp::Ne, usr1)?],
    );
    // its own limits can be read and not set, those of others neither
    rules.insert(
        libc::SYS_prlimit64,
        vec![
            when(0, Dword, SeccompCmpOp::Ne, 0)?,
            when(2, Qword, SeccompCmpOp::Ne, 0)?,
        ],
    );
    let has = |flag: libc::c_int| {
        let flag = u64::from(flag as u32);
        when(0, Qword, SeccompCmpOp::MaskedEq(flag), flag)
    };
    let each = (0..32).map(|b| 1 << b).filter(|f| NEW_WORLDS & f != 0);
    let clone = each.map(has).collect::<Result<_, _>>()?;
    rules.insert(libc::SYS_clone, clone);
    // the same calls by their second numbers (x32), where a kernel still has them
    #[cfg(target_arch = "x86_64")]
    {
        const X32: i64 = 0x4000_0000;
        let twins: Vec<_> = rules.keys().map(|n| (n | X32, vec![])).collect();
        rules.extend(twins);
        rules.extend((512..548).map(|n| (n | X32, vec![])));
    }
    Ok(rules)
}
