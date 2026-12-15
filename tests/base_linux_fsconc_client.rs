//! base_linux_fsconc_client.rs — a REAL fs client for the sqfs (read-only
//! squashfs) server, run CONCURRENTLY with a second identical client against the
//! SAME fs server, natively on Linux. This is the base-linux counterpart of
//! fs_conc_regress: each client opens its OWN session, then re-reads a set of files
//! REPS times and requires byte-identical content (same len + FNV) every pass. If
//! replies crossed between the two concurrent clients on the shared server, a
//! pass would see the wrong bytes and the check would fail.
//!
//! Success = FSCONC_OK (0x635A) from BOTH clients; any mismatch -> 0x635B.
#![no_std]
#![no_main]

use easyrt as e;

const FSCONC_OK: u64 = 0x635A;
const FSCONC_BAD: u64 = 0x635B;

fn fnv1a(buf: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in buf {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

const FILES: [&[u8]; 4] = [b"/small.txt", b"/frag.txt", b"/direct7k.bin", b"/multi.bin"];
const REPS: usize = 25;

fn main() -> ! {
    let fs = match e::endpoint_named(b"fs-open") {
        Some(x) => x,
        None => { e::log(0xB201); e::exit(1) }
    };
    let sess = match e::FsSession::open(fs) {
        Some(s) => s,
        None => { e::log(0xB202); e::exit(1) }
    };
    e::log(0xB210); // SESSION_OPEN

    // Pass 0: record each file's canonical (len, fnv).
    let mut canon_len = [0usize; FILES.len()];
    let mut canon_fnv = [0u64; FILES.len()];
    for (i, path) in FILES.iter().enumerate() {
        match sess.read_all(path) {
            Some((buf, len)) => {
                let b = buf.as_slice();
                canon_len[i] = len;
                canon_fnv[i] = fnv1a(&b[..len]);
            }
            None => { e::log(0xB203 | ((i as u64) << 16)); e::exit(1) }
        }
    }
    e::log(0xB211); // CANON

    // REPS passes: every read must equal the canonical (no crossed replies).
    let mut passes = 0u64;
    for _ in 0..REPS {
        for (i, path) in FILES.iter().enumerate() {
            match sess.read_all(path) {
                Some((buf, len)) => {
                    let b = buf.as_slice();
                    if len != canon_len[i] || fnv1a(&b[..len]) != canon_fnv[i] {
                        e::log(FSCONC_BAD | ((i as u64) << 16));
                        e::exit(1);
                    }
                }
                None => { e::log(0xB204 | ((i as u64) << 16)); e::exit(1) }
            }
        }
        passes += 1;
    }
    e::log(0xB212 | ((passes & 0xffff) << 16)); // PASSES
    e::log(FSCONC_OK);
    e::exit(0);
}

e::easy_entry!(main);
