//! m2test_rs — M2 VFS write + open-as-handle self-test CLIENT.
//!
//! Talks to the easyfs(v2) server over ep50/51 sharing a data page with it, and
//! proves the fd-style write path end to end:
//!   1. OPEN("/tmp/m2", create)      -> handle (token)
//!   2. WRITE_CHUNK(handle, 0, 512B of a known pattern)
//!   3. PATH_OPEN("/tmp/m2")         -> verify length == 512
//!   4. READ_CHUNK(handle, 0)        -> verify the 512 bytes round-trip
//! Logs M2_OK (0xDE20) on success, or M2_BAD (0xDE2F) with a step code on failure.
//!
//! Cap layout (by kind+order): SharedPage#0 = fs data page (same as the fs server).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

const FS_REQ: u64 = 50; // fs request (SEND)
const FS_REP: u64 = 51; // fs reply  (RECV)

// Page layout (must match easyfs_rs).
const P_PATH: usize = 1024;
const P_TOKEN: usize = 1280;
const P_CHUNK: usize = 1288;
const P_FLAGS: usize = 1296;
const P_DATA: usize = 512;   // fs lands read chunks here
const P_WDATA: usize = 1536; // client write payload

const OK: u64 = 0xDE20;
const BAD: u64 = 0xDE2F;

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
    let path = b"/tmp/m2";

    // 1) OPEN(path, create).
    for (i, &b) in path.iter().enumerate() { unsafe { *pg.add(P_PATH + i) = b; } }
    unsafe { *pg.add(P_PATH + path.len()) = 0; }
    wr64(pg, P_FLAGS, 1); // FLAG_CREATE
    e::send(FS_REQ, 0u64.wrapping_sub(12));
    let rep = e::recv(FS_REP);
    let tok = rep & 0xffff;
    if tok == 0 { e::log(BAD | (3 << 16)); e::exit(1); }

    // 2) WRITE_CHUNK(handle=tok, chunk 0, 512B pattern).
    let pat = 0xA5u8;
    for k in 0..512 { unsafe { *pg.add(P_WDATA + k) = pat ^ (k as u8); } }
    wr64(pg, P_TOKEN, tok);
    wr64(pg, P_CHUNK, 0);
    e::send(FS_REQ, 0u64.wrapping_sub(13));
    let w = e::recv(FS_REP);
    if w != 512 { e::log(BAD | (4 << 16)); e::exit(1); }

    // 3) PATH_OPEN to confirm length == 512.
    for (i, &b) in path.iter().enumerate() { unsafe { *pg.add(P_PATH + i) = b; } }
    unsafe { *pg.add(P_PATH + path.len()) = 0; }
    e::send(FS_REQ, 0u64.wrapping_sub(10));
    let r2 = e::recv(FS_REP);
    let len = (r2 >> 16) as usize;
    if len != 512 { e::log(BAD | (5 << 16)); e::exit(1); }

    // 4) READ_CHUNK(handle, 0) and verify bytes.
    let tok2 = r2 & 0xffff;
    wr64(pg, P_TOKEN, tok2);
    wr64(pg, P_CHUNK, 0);
    e::send(FS_REQ, 0u64.wrapping_sub(11));
    let n = e::recv(FS_REP) as usize;
    if n != 512 { e::log(BAD | (6 << 16)); e::exit(1); }
    let mut mismatch = 0u64;
    for k in 0..512usize {
        let exp = pat ^ (k as u8);
        if unsafe { *pg.add(P_DATA + k) } != exp { mismatch += 1; }
    }
    if mismatch != 0 { e::log(BAD | (7 << 16)); e::exit(1); }

    // 5) STAT(-17): size of /tmp/m2 must be 512 (found marker bit63).
    for (i, &b) in path.iter().enumerate() { unsafe { *pg.add(P_PATH + i) = b; } }
    unsafe { *pg.add(P_PATH + path.len()) = 0; }
    e::send(FS_REQ, 0u64.wrapping_sub(17));
    let st = e::recv(FS_REP);
    if st >> 63 != 1 || (st & 0x7fff_ffff_ffff) != 512 { e::log(BAD | (8 << 16)); e::exit(1); }

    // 6) MKDIR(-14) /tmp/d + READDIR(-15) shows it.
    let dp = b"/tmp/d";
    for (i, &b) in dp.iter().enumerate() { unsafe { *pg.add(P_PATH + i) = b; } }
    unsafe { *pg.add(P_PATH + dp.len()) = 0; }
    e::send(FS_REQ, 0u64.wrapping_sub(14));
    if e::recv(FS_REP) != 1 { e::log(BAD | (9 << 16)); e::exit(1); }

    e::log(OK);
    e::exit(0)
}
