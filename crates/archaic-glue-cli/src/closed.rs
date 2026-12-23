//! Whether the container around this program is closed. Our images ask for it (`--closed`), so that one that somebody starts without its walls says so and ends,
//! whoever starts it and however old their deployer is.

const HOW: &str = "start it as a user of its own with --read-only, --cap-drop ALL, --security-opt no-new-privileges and limits on memory and processes, as docs/glue.md says";

/// More than any of ours needs. Where nobody has set a limit there can still be one, of the whole machine's size.
const MEMORY: u64 = 64 << 30;
const PROCESSES: u64 = 4096;

/// What can be seen of the container.
struct Seen {
    /// `/proc/self/status`
    status: String,
    read_only: bool,
    /// The limits of its control group, where they are told.
    memory: Option<String>,
    swap: Option<String>,
    processes: Option<String>,
}

fn open(s: &Seen) -> Option<&'static str> {
    let field = |k: &str| {
        let line = s.status.lines().find_map(|l| l.strip_prefix(k));
        line.map_or("", |l| l.trim_start_matches(':').trim())
    };
    let none = |k: &&str| field(k).is_empty() || field(k).bytes().any(|b| b != b'0');
    // what is no number is no limit
    let over = |l: &str, most: u64| !l.trim().parse::<u64>().is_ok_and(|n| n <= most);
    let (Some(memory), Some(processes)) = (&s.memory, &s.processes) else {
        return Some("its limits on memory and processes can't be seen, which needs cgroup v2");
    };
    if field("Uid").split_whitespace().any(|u| u == "0") || field("Uid").is_empty() {
        Some("its user is root")
    } else if ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"]
        .iter()
        .any(none)
    {
        Some("it has capabilities")
    } else if field("NoNewPrivs") != "1" {
        Some("a program in it could get more rights")
    } else if !s.read_only {
        Some("its root folder can be written")
    } else if over(memory, MEMORY) {
        Some("its memory has no limit")
    } else if s.swap.as_ref().is_some_and(|l| over(l, 0)) {
        Some("it may swap, so its memory has no real limit (--memory-swap as large as --memory)")
    } else if over(processes, PROCESSES) {
        Some("its processes have no limit")
    } else {
        None
    }
}

/// Fails where the container this runs in has not every wall.
pub fn check() -> Result<(), String> {
    let of = |e: &dyn std::fmt::Display| format!("--closed: {e}");
    let limit = |f: &str| std::fs::read_to_string(format!("/sys/fs/cgroup/{f}")).ok();
    let flags = rustix::fs::statvfs("/").map_err(|e| of(&e))?.f_flag;
    let seen = Seen {
        status: std::fs::read_to_string("/proc/self/status").map_err(|e| of(&e))?,
        read_only: flags.contains(rustix::fs::StatVfsMountFlags::RDONLY),
        memory: limit("memory.max"),
        swap: limit("memory.swap.max"),
        processes: limit("pids.max"),
    };
    match open(&seen) {
        Some(what) => Err(format!("this container is not closed: {what}. {HOW}")),
        None => Ok(()),
    }
}

/// A route to everywhere, in `/proc/net/route` and `/proc/net/ipv6_route`.
fn leads_out(v4: &str, v6: &str) -> bool {
    let column = |l: &str, n: usize| l.split_whitespace().nth(n).unwrap_or_default().to_string();
    let four = v4
        .lines()
        .skip(1)
        .any(|l| column(l, 1) == "00000000" && column(l, 7) == "00000000");
    // the kernel's own entry for what leads nowhere is on `lo`
    let six = v6.lines().any(|l| {
        column(l, 0).bytes().all(|b| b == b'0')
            && column(l, 1) == "00"
            && column(l, 9) != "lo"
            && !l.is_empty()
    });
    four || six
}

/// Fails on a network with a way out, for what has no use for one.
pub fn no_way_out() -> Result<(), String> {
    let read = |f: &str| std::fs::read_to_string(f).unwrap_or_default();
    match leads_out(&read("/proc/net/route"), &read("/proc/net/ipv6_route")) {
        true => Err("this container is not closed: its network leads out. Put it on an internal one (docker network create --internal), as docs/glue.md says".into()),
        false => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_missing_wall_is_named() {
        let status = |caps: &str, nnp: &str| {
            let all = ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"];
            let caps: String = all.iter().map(|c| format!("{c}:\t{caps}\n")).collect();
            format!("Name:\tglue\nUid:\t65532\t65532\t65532\t65532\nNoNewPrivs:\t{nnp}\n{caps}")
        };
        let none = "0000000000000000";
        let shut = || Seen {
            status: status(none, "1"),
            read_only: true,
            memory: Some("2415919104\n".into()),
            swap: Some("0\n".into()),
            processes: Some("256\n".into()),
        };
        assert_eq!(open(&shut()), None);
        // a kernel that can't swap has no such file
        assert_eq!(
            open(&Seen {
                swap: None,
                ..shut()
            }),
            None
        );
        let only_bounding = shut()
            .status
            .replace("CapBnd:\t0000000000000000", "CapBnd:\t00000000a80425fb");
        for (seen, what) in [
            (
                Seen {
                    status: status("00000000a80425fb", "1"),
                    ..shut()
                },
                "capabilities",
            ),
            (
                Seen {
                    status: only_bounding,
                    ..shut()
                },
                "capabilities",
            ),
            (
                Seen {
                    status: String::new(),
                    ..shut()
                },
                "root",
            ),
            (
                Seen {
                    status: status(none, "0"),
                    ..shut()
                },
                "more rights",
            ),
            (
                Seen {
                    read_only: false,
                    ..shut()
                },
                "written",
            ),
            (
                Seen {
                    memory: Some("max\n".into()),
                    ..shut()
                },
                "memory",
            ),
            (
                Seen {
                    processes: Some("max\n".into()),
                    ..shut()
                },
                "processes",
            ),
            (
                Seen {
                    processes: Some("154173\n".into()),
                    ..shut()
                },
                "processes",
            ),
            // an older kind of control group has none of these
            (
                Seen {
                    memory: None,
                    ..shut()
                },
                "cgroup v2",
            ),
            (
                Seen {
                    processes: None,
                    ..shut()
                },
                "cgroup v2",
            ),
            (
                Seen {
                    memory: Some("many".into()),
                    ..shut()
                },
                "memory",
            ),
            (
                Seen {
                    swap: Some("max\n".into()),
                    ..shut()
                },
                "swap",
            ),
            (
                Seen {
                    swap: Some("2415919104\n".into()),
                    ..shut()
                },
                "swap",
            ),
            // also when only one of the four is root's
            (
                Seen {
                    status: shut().status.replace("Uid:\t65532", "Uid:\t0"),
                    ..shut()
                },
                "root",
            ),
            (
                Seen {
                    status: shut().status.replace("65532\nNo", "0\nNo"),
                    ..shut()
                },
                "root",
            ),
        ] {
            assert!(open(&seen).is_some_and(|w| w.contains(what)), "{what}");
        }
    }

    #[test]
    fn a_network_that_leads_out_is_known() {
        let head =
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n";
        let near = "eth0\t00001DAC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n";
        let out = "eth0\t00000000\t01001DAC\t0003\t0\t0\t0\t00000000\t0\t0\t0\n";
        let zero = "0".repeat(32);
        let six = |dev: &str| {
            format!("{zero} 00 {zero} 00 {zero} ffffffff 00000001 00000000 00200200 {dev}\n")
        };
        assert!(!leads_out(&format!("{head}{near}"), &six("lo")));
        assert!(!leads_out(head, ""));
        assert!(!leads_out("", ""));
        assert!(leads_out(&format!("{head}{near}{out}"), ""));
        assert!(leads_out(head, &six("eth0")));
    }
}
