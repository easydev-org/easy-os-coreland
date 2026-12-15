//! base_linux_fs_client.rs — a REAL fs client doing a full WRITE + READ-BACK on the
//! real minixfs server (over the host-file block driver), natively on Linux.
//! It opens a Genode-style session, writes a 1000-byte pattern to /nwrite.bin,
//! reads it back, and verifies byte-for-byte. Success = 0xB00F + exit 0.

#![no_std]
#![no_main]

use easyrt as e;

const OPEN_FAIL: u64 = 0xB001;
const WRITE_FAIL: u64 = 0xB003;
const READ_FAIL: u64 = 0xB002;
const MISMATCH: u64 = 0xB004;
const SESSION_OPEN: u64 = 0xB020;
const OK: u64 = 0xB00F;

fn main() -> ! {
    let fs = match e::endpoint_named(b"fs-open") {
        Some(x) => x,
        None => { e::log(OPEN_FAIL); e::exit(1) }
    };
    let sess = match e::FsSession::open(fs) {
        Some(s) => s,
        None => { e::log(OPEN_FAIL | (1 << 16)); e::exit(1) }
    };
    e::log(SESSION_OPEN);

    // WRITE a known 1000-byte pattern.
    let mut pattern = [0u8; 1000];
    let mut i = 0usize;
    while i < pattern.len() { pattern[i] = (i as u8).wrapping_mul(7).wrapping_add(3); i += 1; }
    if !sess.write_all(b"/nwrite.bin", &pattern) {
        e::log(WRITE_FAIL); e::exit(1);
    }
    e::log(0xB021); // write reported success
    // READ it back and compare byte-for-byte.
    match sess.read_all(b"/nwrite.bin") {
        Some((buf, len)) => {
            let b = buf.as_slice();
            if len != pattern.len() { e::log(MISMATCH | (1 << 16)); e::exit(1); }
            let mut k = 0usize;
            while k < len { if b[k] != pattern[k] { e::log(MISMATCH); e::exit(1); } k += 1; }
        }
        None => { e::log(READ_FAIL | (1 << 16)); e::exit(1) }
    }
    e::log(OK);
    e::exit(0);
}

e::easy_entry!(main);
