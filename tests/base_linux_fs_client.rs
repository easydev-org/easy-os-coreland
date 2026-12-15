//! base_linux_fs_client.rs — a REAL fs client that opens a Genode-style session on
//! the real minixfs server (run natively on Linux). The full handshake mints a
//! reply endpoint, transfers its cap (SCM_RIGHTS on Linux), and receives the
//! server's per-session endpoint cap back. Success = a bound session (logs 0xB020)
//! and a clean exit.
//!
//! (Dataspace buffer RPC — file read/write — rides a second capability transfer
//! that is a known follow-up; the session handshake below is what this proves.)

#![no_std]
#![no_main]

use easyrt as e;

const OPEN_FAIL: u64 = 0xB001;
const SESSION_OPEN: u64 = 0xB020;
const OK: u64 = 0xB00F;

fn main() -> ! {
    let fs = match e::endpoint_named(b"fs-open") {
        Some(x) => x,
        None => { e::log(OPEN_FAIL); e::exit(1) }
    };
    let _sess = match e::FsSession::open(fs) {
        Some(s) => s,
        None => { e::log(OPEN_FAIL | (1 << 16)); e::exit(1) }
    };
    e::log(SESSION_OPEN); // full session handshake (cap transfer) succeeded
    e::log(OK);
    e::exit(0);
}

e::easy_entry!(main);
