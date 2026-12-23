//! What the system would load for a program before its first line runs.
#[path = "common/elf.rs"]
mod elf;

use archaic_glue_cli::loaded::nothing_else;
use elf::{LOADER, elf, plain};

#[test]
fn a_program_that_asks_for_more_is_refused() {
    assert_eq!(nothing_else(&plain("")), Ok(()));
    // this program itself, which is made as a function's is
    let own = std::fs::read(env!("CARGO_BIN_EXE_glue")).unwrap();
    assert_eq!(nothing_else(&own), Ok(()));
    let libc = (1, "libc.so.6");
    for (program, why) in [
        (elf(LOADER, &[libc, (1, "libz.so.1")], ""), "libz.so.1"),
        (elf(LOADER, &[(1, "/tmp/libc.so.6")], ""), "/tmp/libc.so.6"),
        (elf(LOADER, &[(1, "")], ""), "``"),
        (elf(LOADER, &[libc, (15, "/tmp")], ""), "RPATH"),
        (elf(LOADER, &[libc, (29, "$ORIGIN")], ""), "RUNPATH"),
        (elf(LOADER, &[libc, (0x6fff_fefc, "x.so")], ""), "AUDIT"),
        (elf(LOADER, &[libc, (0x6fff_fefb, "x.so")], ""), "AUDIT"),
        (elf(LOADER, &[libc, (0x7fff_ffff, "x.so")], ""), "FILTER"),
        (elf(LOADER, &[libc, (0x7fff_fffd, "x.so")], ""), "AUXILIARY"),
        (elf("/tmp/ld.so", &[libc], ""), "/tmp/ld.so"),
        (b"#!/bin/sh\n".to_vec(), "no program"),
        (vec![], "no program"),
    ] {
        let e = nothing_else(&program).unwrap_err();
        assert!(e.contains(why), "{why}: {e}");
    }
}

/// Whatever is damaged or doubled is refused, and nothing in it makes this one stop.
#[test]
fn a_program_that_can_not_be_read_for_sure_is_refused() {
    let good = plain("");
    for n in 0..good.len() {
        assert!(nothing_else(&good[..n]).is_err(), "{n}");
    }
    let with = |at: usize, bytes: &[u8]| {
        let mut b = good.clone();
        b[at..at + bytes.len()].copy_from_slice(bytes);
        nothing_else(&b)
    };
    let head = |n: usize| 64 + n * 56;
    // the kernel would read another folder than the loader: the list lies in memory where it does not in the file
    assert!(with(head(2) + 16, &8u64.to_le_bytes()).is_err());
    // two lists, no list, two interpreters
    assert!(with(head(0), &2u32.to_le_bytes()).is_err());
    assert!(with(head(2), &4u32.to_le_bytes()).is_err());
    assert!(with(head(2), &3u32.to_le_bytes()).is_err());
    // numbers that run over
    for at in (head(0)..head(3)).step_by(8) {
        let _ = with(at, &[0xff; 8]);
    }
    for at in 0..good.len() - 1 {
        let _ = with(at, &[0xff]);
    }
}
