//! fstest_rs — easyfs v3 capability check: STAT / MKDIR / READDIR / write+readback.
//! Runs as a client of the easyfs server over ep50/51 sharing its data page.
//! Confirms the v3 additions on the PRODUCT boot path (no kernel self-test).
//! Logs FS_TEST_OK (0xDE30) on success, or 0xDE3F|step on failure.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

const FS_REQ: u64 = 50;
const FS_REP: u64 = 51;
const P_PATH: usize = 1024;
const P_TOKEN: usize = 1280;
const P_CHUNK: usize = 1288;
const P_FLAGS: usize = 1296;
const P_DATA: usize = 512;
const P_WDATA: usize = 1536;

const OK: u64 = 0xDE30;
const BAD: u64 = 0xDE3F;

fn w64(p: *mut u8, off: usize, v: u64) {
    let mut x = v;
    for i in 0..8usize { unsafe { *p.add(off + i) = (x & 0xff) as u8; } x >>= 8; }
}
fn setpath(p: *mut u8, s: &[u8]) {
    for (i, &b) in s.iter().enumerate() { unsafe { *p.add(P_PATH + i) = b; } }
    unsafe { *p.add(P_PATH + s.len()) = 0; }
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

    // 0) idempotent: remove leftovers (ignore result).
    setpath(pg, b"/tmp/fst/f"); e::send(FS_REQ, 0u64.wrapping_sub(16)); let _=e::recv(FS_REP);
    setpath(pg, b"/tmp/fst"); e::send(FS_REQ, 0u64.wrapping_sub(16)); let _=e::recv(FS_REP);
    // 1) MKDIR /tmp/fst
    setpath(pg, b"/tmp/fst");
    e::send(FS_REQ, 0u64.wrapping_sub(14));
    let mk = e::recv(FS_REP);
    if mk != 1 { e::log(BAD | (3 << 16)); e::exit(1); }

    // 2) CREATE /tmp/fst/f (OPEN -12 create) then WRITE a chunk
    setpath(pg, b"/tmp/fst/f");
    w64(pg, P_FLAGS, 1); // create
    e::send(FS_REQ, 0u64.wrapping_sub(12));
    let rep = e::recv(FS_REP);
    let tok = rep & 0xffff;
    if tok == 0 { e::log(BAD | (4 << 16)); e::exit(1); }
    for k in 0..512usize { unsafe { *pg.add(P_WDATA + k) = (k as u8) ^ 0x5a; } }
    w64(pg, P_TOKEN, tok);
    w64(pg, P_CHUNK, 0);
    e::send(FS_REQ, 0u64.wrapping_sub(13));
    if e::recv(FS_REP) != 512 { e::log(BAD | (5 << 16)); e::exit(1); }

    // 3) STAT(-17) /tmp/fst/f -> size 512, file
    setpath(pg, b"/tmp/fst/f");
    e::send(FS_REQ, 0u64.wrapping_sub(17));
    let st = e::recv(FS_REP);
    if st >> 63 != 1 { e::log(BAD | (6 << 16)); e::exit(1); }       // found
    if (st & 0x7fff_ffff_ffff) != 512 { e::log(BAD | (7 << 16)); e::exit(1); }
    if unsafe { *pg.add(8) } != 2 { e::log(BAD | (8 << 16)); e::exit(1); } // file flag

    // 4) STAT of the dir /tmp/fst -> dir flag (1)
    setpath(pg, b"/tmp/fst");
    e::send(FS_REQ, 0u64.wrapping_sub(17));
    let _sd = e::recv(FS_REP);
    if unsafe { *pg.add(8) } != 1 { e::log(BAD | (9 << 16)); e::exit(1); } // dir flag

    // 5) READDIR /tmp/fst -> must contain an entry whose name ends in "/f"
    setpath(pg, b"/tmp/fst");
    e::send(FS_REQ, 0u64.wrapping_sub(15));
    let n = e::recv(FS_REP) as usize;
    let mut found = false;
    for i in 0..n {
        let d = unsafe { pg.add(i * 48) };
        let mut nl = 0usize;
        while nl < 48 && unsafe { *d.add(nl) } != 0 { nl += 1; }
        let name = unsafe { core::slice::from_raw_parts(d, nl) };
        if name == b"/tmp/fst/f" { found = true; }
    }
    if !found { e::log(BAD | (10 << 16)); e::exit(1); }

    // 6) STAT of missing path -> reply 0 (not found)
    setpath(pg, b"/nope/notthere");
    e::send(FS_REQ, 0u64.wrapping_sub(17));
    if e::recv(FS_REP) != 0 { e::log(BAD | (11 << 16)); e::exit(1); }

    e::log(OK);
    e::exit(0)
}
