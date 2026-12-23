//! In a container `glue` is process 1, and every process whose parent is gone becomes a child of process 1. One that ends there and is not collected keeps its
//! place among the container's processes for good: a compiler that was cut off leaves some each time.

/// As process 1: goes on in a child, while this process hands signals on to it, collects whatever ends, and ends with it. Else nothing. Before any thread.
pub fn split() {
    if std::process::id() != 1 {
        return;
    }
    // SAFETY: there is one thread, and the child goes on as this process would have
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        let mut before: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::sigprocmask(libc::SIG_BLOCK, &all, &mut before);
        let child = libc::fork();
        if child <= 0 {
            // it could not split: then it does the work itself, as before
            libc::sigprocmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
            return;
        }
        loop {
            let mut signal = 0;
            libc::sigwait(&all, &mut signal);
            if signal != libc::SIGCHLD {
                libc::kill(child, signal);
                continue;
            }
            // one signal can stand for several
            loop {
                let mut how = 0;
                match libc::waitpid(-1, &mut how, libc::WNOHANG) {
                    p if p == child && libc::WIFEXITED(how) => libc::_exit(libc::WEXITSTATUS(how)),
                    p if p == child => libc::_exit(128 + libc::WTERMSIG(how)),
                    p if p <= 0 => break,
                    _ => {}
                }
            }
        }
    }
}
