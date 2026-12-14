//! servman_test_rs — M3 client: drives servman to spawn a program by path with
//! argv, then LS the process table. Proves spawn-by-path + argv delivery + the
//! process-tree query end to end.
//!
//! Cap layout (by kind+order): SharedPage#0 = fs/req page (shared with servman),
//! SharedPage#1 = the startup page servman maps into the child.
//! Endpoints by id: fs ep50/51, servman ep90/91.
//!
//! Logs M3_OK(0xDE40) when SPAWN returned a tid AND LS shows >=1 child, else M3_BAD.
//! Uses libeasyrt's SharedPage + safe LE codecs (no raw pointers / unsafe).

#![no_std]
#![no_main]

use libeasyrt as e;

const SVC_REQ: u64 = 90;
const SVC_REP: u64 = 91;

const R_PATH: usize = 1024;
const R_ARGC: usize = 1280;
const R_ARGV: usize = 1288;
const R_BLOB: usize = 2048;

const OK: u64 = 0xDE40;
const BAD: u64 = 0xDE4F;

#[allow(unsafe_code)] // scoped: only the #[no_mangle] entry symbol
#[no_mangle]
pub extern "C" fn _start() -> ! { server_main() }

fn server_main() -> ! {
    let slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
        Some(s) => s, None => { e::log(BAD | (1 << 16)); e::exit(1) }
    };
    let mut page = match e::SharedPage::map(slot, 4096) {
        Some(p) => p, None => { e::log(BAD | (2 << 16)); e::exit(1) }
    };

    // Request: SPAWN("/bin/m3argv", argv=["hello-argv"]).
    let path = b"/bin/m3argv";
    e::wr_cstr(page.as_mut_slice(), R_PATH, path);
    e::wr_u64(page.as_mut_slice(), R_ARGC, 1);
    let a0 = b"hello-argv";
    e::wr_u64(page.as_mut_slice(), R_ARGV, 0);
    e::wr_u64(page.as_mut_slice(), R_ARGV + 8, a0.len() as u64);
    for (i, &b) in a0.iter().enumerate() { e::wr_u8(page.as_mut_slice(), R_BLOB + i, b); }

    e::send(SVC_REQ, 0u64.wrapping_sub(3));
    let tid = e::recv(SVC_REP);
    if tid == 0 { e::log(BAD | (3 << 16)); e::exit(1); }

    e::sleep(20);
    e::send(SVC_REQ, 0u64.wrapping_sub(2)); // LS
    let n = e::recv(SVC_REP);
    if n == 0 { e::log(BAD | (4 << 16)); e::exit(1); }
    let t0 = e::rd_u64(page.as_slice(), 0);
    if t0 != tid { e::log(BAD | (5 << 16)); e::exit(1); }

    e::log(OK);
    e::exit(0)
}
