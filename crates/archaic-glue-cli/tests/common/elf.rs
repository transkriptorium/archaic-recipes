//! A program as far as the system's loader reads it, and nothing in it that runs.
#![allow(dead_code)]

pub const LOADER: &str = if cfg!(target_arch = "aarch64") {
    "/lib/ld-linux-aarch64.so.1"
} else {
    "/lib64/ld-linux-x86-64.so.2"
};

/// `names`: tag and text, such as `(1, "libc.so.6")` for a library it needs. `more` is only there to tell programs apart.
pub fn elf(interpreter: &str, names: &[(u64, &str)], more: &str) -> Vec<u8> {
    let mut texts = vec![0];
    let mut dynamic: Vec<(u64, u64)> = vec![];
    for (tag, name) in names {
        dynamic.push((*tag, texts.len() as u64));
        texts.extend(name.bytes().chain([0]));
    }
    let head = 64 + 3 * 56;
    let interpreter: Vec<u8> = interpreter.bytes().chain([0]).collect();
    let texts_at = head + interpreter.len();
    let dynamic_at = (texts_at + texts.len()).next_multiple_of(8);
    dynamic.extend([(5, texts_at as u64), (10, texts.len() as u64), (0, 0)]);
    let end = dynamic_at + dynamic.len() * 16 + more.len();

    let machine: u16 = if cfg!(target_arch = "aarch64") {
        183
    } else {
        62
    };
    let mut b = b"\x7fELF\x02\x01\x01".to_vec();
    b.resize(16, 0);
    b.extend(3u16.to_le_bytes());
    b.extend(machine.to_le_bytes());
    b.extend(1u32.to_le_bytes());
    for n in [0u64, 64, 0] {
        b.extend(n.to_le_bytes());
    }
    b.extend(0u32.to_le_bytes());
    for n in [64u16, 56, 3, 64, 0, 0] {
        b.extend(n.to_le_bytes());
    }
    let dynamic_size = dynamic.len() * 16;
    for (kind, at, size) in [
        (3u32, head, interpreter.len()),
        (1, 0, end),
        (2, dynamic_at, dynamic_size),
    ] {
        b.extend(kind.to_le_bytes());
        b.extend(4u32.to_le_bytes());
        for n in [at, at, at, size, size, 8] {
            b.extend((n as u64).to_le_bytes());
        }
    }
    b.extend(interpreter);
    b.extend(texts);
    b.resize(dynamic_at, 0);
    for (tag, value) in dynamic {
        b.extend(tag.to_le_bytes());
        b.extend(value.to_le_bytes());
    }
    b.extend(more.bytes());
    b
}

/// What every function needs.
pub fn plain(more: &str) -> Vec<u8> {
    elf(LOADER, &[(1, "libgcc_s.so.1"), (1, "libc.so.6")], more)
}
