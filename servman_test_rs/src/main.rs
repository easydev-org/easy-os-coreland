//! servman_test_rs — M3 client: drives servman to spawn a program by path with
//! argv, then LS the process table. Proves spawn-by-path + argv delivery + the
//! process-tree query end to end.
//!
//! Cap layout (by kind+order): SharedPage#0 = fs/req page (shared with servman),
//! SharedPage#1 = the startup page servman maps into the child (server owns it; the
//! client is granted it only so ordering works — it does not write it).
//! Endpoints by id: fs ep50/51, servman ep90/91.
//!
//! Logs M3_OK(0xDE40) when SPAWN returned a tid AND LS shows >=1 child, else M3_BAD.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

const SVC_REQ: u64 = 90;
const SVC_REP: u64 = 91;

const R_PATH: usize = 1024;
const R_ARGC: usize = 1280;
const R_ARGV: usize = 1288;
const R_BLOB: usize = 2048;

const OK: u64 = 0xDE40;
const BAD: u64 = 0xDE4F;

fn wr64(p: *mut u8, off: usize, v: u64) {
    let mut x = v;
    for i in 0..8usize { unsafe { *p.add(off + i) = (x & 0xff) as u8; } x >>= 8; }
}
fn rd64(p: *const u8, off: usize) -> u64 {
    let mut v = 0u64; let mut i = 7i32;
    while i >= 0 { v = (v << 8) | unsafe { *p.add(off + i as usize) } as u64; i -= 1; }
    v
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
        Some(s) => s, None => { e::log(BAD | (1 << 16)); e::exit(1) }
    };
    let base = match e::map_shared(slot) {
        Some(v) => v, None => { e::log(BAD | (2 << 16)); e::exit(1) }
    };
    let pg = base as *mut u8;

    // Request: SPAWN("/bin/m3argv", argv=["hello-argv"]).
    let path = b"/bin/m3argv";
    for (i, &b) in path.iter().enumerate() { unsafe { *pg.add(R_PATH + i) = b; } }
    unsafe { *pg.add(R_PATH + path.len()) = 0; }
    wr64(pg, R_ARGC, 1);
    // argv[0] = "hello-argv" at blob offset 0
    let a0 = b"hello-argv";
    wr64(pg, R_ARGV, 0);              // offset within blob
    wr64(pg, R_ARGV + 8, a0.len() as u64);
    for (i, &b) in a0.iter().enumerate() { unsafe { *pg.add(R_BLOB + i) = b; } }

    e::send(SVC_REQ, 0u64.wrapping_sub(3));
    let tid = e::recv(SVC_REP);
    if tid == 0 { e::log(BAD | (3 << 16)); e::exit(1); }

    // Give the child time to run (it logs M3_ARGV itself); then LS the table.
    e::sleep(20);
    e::send(SVC_REQ, 0u64.wrapping_sub(2)); // LS
    let n = e::recv(SVC_REP);
    if n == 0 { e::log(BAD | (4 << 16)); e::exit(1); }
    // First entry tid should be our child's tid.
    let t0 = rd64(pg, 0);
    if t0 != tid { e::log(BAD | (5 << 16)); e::exit(1); }

    e::log(OK);
    e::exit(0)
}
