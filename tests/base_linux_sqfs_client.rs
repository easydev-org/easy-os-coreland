//! base_linux_sqfs_client.rs — a REAL fs client that reads a file from a read-only
//! squashfs server (sqfs_rs), natively on Linux. Opens a Genode-style session on the
//! fs OPEN endpoint and reads /hello.txt, verifying its contents. Proves the sqfs
//! product server serves real reads.

#![no_std]
#![no_main]

use easyrt as e;

const OPEN_FAIL: u64 = 0xB101;
const READ_FAIL: u64 = 0xB102;
const MISMATCH: u64 = 0xB104;
const SESSION_OPEN: u64 = 0xB120;
const OK: u64 = 0xB10F;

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

    // Read /hello.txt from the squashfs image and verify its bytes.
    match sess.read_all(b"/hello.txt") {
        Some((buf, len)) => {
            let want = b"hello from squashfs\n";
            let b = buf.as_slice();
            if len != want.len() || &b[..len] != want {
                e::log(MISMATCH | (((len as u64) & 0xffff) << 16));
                e::exit(1);
            }
        }
        None => { e::log(READ_FAIL); e::exit(1) }
    }
    // A missing file must surface as an error (read-only fs, correct errno).
    match sess.try_read_all(b"/nope.bin") {
        Err(e::fs::ERR_NOENT) => {}
        _ => { e::log(READ_FAIL | (2 << 16)); e::exit(1) }
    }
    e::log(OK);
    e::exit(0);
}

e::easy_entry!(main);
