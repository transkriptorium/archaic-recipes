//! The memory budget: what the pages of all runs of a process may need together.
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const KIB: u64 = 1024;

static PROCESS: OnceLock<Arc<Budget>> = OnceLock::new();

/// A budget of memory in bytes, handed out in the order it was asked for, so a large page is never starved by small ones. It counts what pages say they
/// need; it measures nothing.
pub struct Budget {
    /// One permit per KiB.
    free: Arc<Semaphore>,
    total: u64,
    reserved: AtomicU64,
    peak: AtomicU64,
    /// Whose turn it is to reserve; see `turn`.
    turn: tokio::sync::Mutex<()>,
}

impl Budget {
    /// Whole KiB, at most 4 TiB.
    pub fn new(bytes: u64) -> Arc<Budget> {
        let kib = (bytes / KIB).min(u64::from(u32::MAX));
        Arc::new(Budget {
            free: Arc::new(Semaphore::new(kib as usize)),
            total: kib * KIB,
            reserved: 0.into(),
            peak: 0.into(),
            turn: Default::default(),
        })
    }

    /// The one budget of this process: `set_process`, else half of the machine's memory or of the container's limit, whichever is smaller; 4 GiB if
    /// neither can be read.
    pub fn process() -> Arc<Budget> {
        PROCESS
            .get_or_init(|| {
                let read = |p| std::fs::read_to_string(p).unwrap_or_default();
                let (mem, cgroup) = (read("/proc/meminfo"), read("/proc/self/cgroup"));
                let limit = memory_limit(&mem, &cgroup, Path::new("/sys/fs/cgroup"));
                Budget::new(limit.map_or(4 << 30, |l| l / 2))
            })
            .clone()
    }

    /// Sets the process budget. An error once it is in use: any run started without a budget of its own uses it.
    pub fn set_process(bytes: u64) -> Result<(), String> {
        PROCESS
            .set(Budget::new(bytes))
            .map_err(|_| "the memory budget is already in use".into())
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// Bytes reserved now; 0 when nothing runs.
    pub fn reserved(&self) -> u64 {
        self.reserved.load(SeqCst)
    }

    /// The most bytes reserved at once.
    pub fn peak(&self) -> u64 {
        self.peak.load(SeqCst)
    }

    /// A page's turn to reserve, in the order they came; it keeps it until it has all it needs. A page may reserve in two parts and holds the first while it
    /// waits for the second. If another page could wait for memory at the same time, the two could wait for each other for ever. So everybody who is
    /// waiting is behind the one whose turn it is, and that one waits only for pages that already have all they need and will give it back. Who needs no
    /// waiting (`try_reserve`) needs no turn.
    pub(crate) async fn turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.turn.lock().await
    }

    /// In one's turn: waits for `bytes`, which must not exceed `total`. Async on purpose: a thread that waited here could be the one that has to finish first.
    pub(crate) async fn reserve(self: &Arc<Self>, bytes: u64) -> Reservation {
        let kib = bytes.div_ceil(KIB);
        debug_assert!(kib * KIB <= self.total);
        let permit = self.free.clone().acquire_many_owned(kib as u32).await;
        self.taken(kib, permit.expect("the semaphore is never closed"))
    }

    /// `bytes`, at most `total`, if they are free now. It takes nothing from the one who waits: what comes back goes to that one first.
    pub(crate) fn try_reserve(self: &Arc<Self>, bytes: u64) -> Option<Reservation> {
        let kib = bytes.div_ceil(KIB);
        let permit = self.free.clone().try_acquire_many_owned(kib as u32).ok()?;
        Some(self.taken(kib, permit))
    }

    fn taken(self: &Arc<Self>, kib: u64, permit: OwnedSemaphorePermit) -> Reservation {
        let now = self.reserved.fetch_add(kib * KIB, SeqCst) + kib * KIB;
        self.peak.fetch_max(now, SeqCst);
        Reservation {
            budget: self.clone(),
            bytes: kib * KIB,
            permit,
        }
    }
}

/// Reserved memory; it goes back when this is dropped.
pub(crate) struct Reservation {
    budget: Arc<Budget>,
    bytes: u64,
    permit: OwnedSemaphorePermit,
}

impl Reservation {
    /// Changes it to `bytes`, which must not exceed the total: waits for what is missing, or gives back what is too much.
    pub(crate) async fn resize(&mut self, bytes: u64) {
        let new = bytes.div_ceil(KIB) * KIB;
        if new > self.bytes {
            let mut more = self.budget.reserve(new - self.bytes).await;
            // what `more` counts is counted here from now on
            self.permit.merge(
                more.permit
                    .split(more.permit.num_permits())
                    .expect("all of them"),
            );
            self.bytes += std::mem::take(&mut more.bytes);
        } else {
            let less = self.bytes - new;
            self.budget.reserved.fetch_sub(less, SeqCst);
            self.bytes = new;
            drop(self.permit.split((less / KIB) as usize));
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        // before the permit goes back, so the count never exceeds the total
        self.budget.reserved.fetch_sub(self.bytes, SeqCst);
    }
}

/// The smallest of the machine's memory and every limit from this process's cgroup up to the root, v2 or v1; None when none can be read.
fn memory_limit(meminfo: &str, cgroup: &str, root: &Path) -> Option<u64> {
    let machine = meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next())
        .and_then(|kib| kib.parse::<u64>().ok())
        .map(|kib| kib * KIB);
    let limits = cgroup.lines().flat_map(|l| {
        let mut parts = l.splitn(3, ':').skip(1);
        let (kind, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let (base, file) = if kind.is_empty() {
            (root.to_path_buf(), "memory.max")
        } else if kind.split(',').any(|c| c == "memory") {
            (root.join("memory"), "memory.limit_in_bytes")
        } else {
            return vec![];
        };
        // inside a container the path may be the host's: what does not exist is skipped, and the root always counts
        Path::new(path.trim_start_matches('/'))
            .ancestors()
            .filter_map(|p| std::fs::read_to_string(base.join(p).join(file)).ok())
            .filter_map(|t| t.trim().parse::<u64>().ok())
            .collect()
    });
    machine.into_iter().chain(limits).min()
}

/// Bytes for a message.
pub fn size(bytes: u64) -> String {
    let mut n = bytes as f64;
    for unit in ["bytes", "KiB", "MiB", "GiB", "TiB", "PiB"] {
        if n < 1024.0 {
            let digits = usize::from(unit != "bytes");
            return format!("{n:.digits$} {unit}");
        }
        n /= 1024.0;
    }
    format!("{n:.1} EiB")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_smallest_limit_counts() {
        let root = std::env::temp_dir().join(format!("ar-cgroup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("memory")).unwrap();
        let mem = "MemFree: 1 kB\nMemTotal:       1000 kB\n";
        assert_eq!(memory_limit("", "", &root), None);
        assert_eq!(memory_limit(mem, "0::/a/b\n", &root), Some(1_024_000));
        std::fs::write(root.join("a/b/memory.max"), "max\n").unwrap();
        assert_eq!(memory_limit(mem, "0::/a/b\n", &root), Some(1_024_000));
        // a parent's limit binds too
        std::fs::write(root.join("a/memory.max"), "5000\n").unwrap();
        assert_eq!(memory_limit(mem, "0::/a/b\n", &root), Some(5000));
        // v1, with the host's path inside a container
        std::fs::write(root.join("memory/memory.limit_in_bytes"), "7000\n").unwrap();
        let v1 = "5:cpu:/x\n4:memory:/docker/abc\n";
        assert_eq!(memory_limit(mem, v1, &root), Some(7000));
        assert_eq!(memory_limit("", v1, &root), Some(7000));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn a_large_request_is_not_starved_and_a_dropped_one_leaves_nothing() {
        let b = Budget::new(10 * KIB + 5);
        assert_eq!(b.total(), 10 * KIB);
        let small = b.reserve(1).await;
        assert_eq!(b.reserved(), KIB);
        let mut large = Box::pin(b.reserve(10 * KIB));
        let wait = Duration::from_millis(5);
        assert!(tokio::time::timeout(wait, &mut large).await.is_err());
        // it came later, so it waits behind the large one though it would fit
        assert!(tokio::time::timeout(wait, b.reserve(1)).await.is_err());
        assert!(b.try_reserve(1).is_none());
        drop(large);
        let next = tokio::time::timeout(wait, b.reserve(9 * KIB)).await;
        assert_eq!((b.reserved(), b.peak()), (10 * KIB, 10 * KIB));
        drop((small, next));
        assert_eq!((b.reserved(), b.free.available_permits()), (0, 10));
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(size(12), "12 bytes");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(size(32 << 30), "32.0 GiB");
        assert_eq!(size(u64::MAX), "16.0 EiB");
    }
}
