//! sqtest_rs — reads files from the squashfs server (sqfs_rs) over ep50/51 and
//! logs a checksum, to prove the reader is byte-correct against `unsquashfs`.
//! Protocol (same shape as easyfs): PATH_OPEN(-10) path@1024 -> (len<<16)|1;
//! READ_CHUNK(-11) chunk@1288 -> n bytes at page[512..].
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use libeasyrt as e;

const FS_REQ: u64 = 50;
const FS_REP: u64 = 51;
const P_PATH: usize = 1024;
const P_CHUNK: usize = 1288;
const P_DATA: usize = 512;

const OK: u64 = 0xDE50;
const BAD: u64 = 0xDE5F;

fn setpath(pg: *mut u8, s: &[u8]) {
    for (i, &b) in s.iter().enumerate() { unsafe { *pg.add(P_PATH + i) = b; } }
    unsafe { *pg.add(P_PATH + s.len()) = 0; }
}
fn w64(p: *mut u8, off: usize, v: u64) {
    let mut x = v;
    for i in 0..8usize { unsafe { *p.add(off + i) = (x & 0xff) as u8; } x >>= 8; }
}

fn read_file(pg: *mut u8, path: &[u8]) -> Option<(u32, u64)> {
    setpath(pg, path);
    e::send(FS_REQ, 0u64.wrapping_sub(10));
    let rep = e::recv(FS_REP);
    if rep == 0 { return None; }
    let len = (rep >> 16) as usize;
    let mut h: u64 = 1469598103934665603; // FNV-1a
    let mut got = 0usize;
    let mut chunk = 0usize;
    while got < len {
        w64(pg, P_CHUNK, chunk as u64);
        e::send(FS_REQ, 0u64.wrapping_sub(11));
        let n = e::recv(FS_REP) as usize;
        if n == 0 { break; }
        for k in 0..n {
            let b = unsafe { *pg.add(P_DATA + k) };
            h ^= b as u64; h = h.wrapping_mul(1099511628211);
        }
        got += n;
        chunk += 1;
    }
    Some((len as u32, h))
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { Some(s) => s, None => { e::log(BAD | (1<<16)); e::exit(1); } };
    let base = match e::map_shared(slot) { Some(v) => v, None => { e::log(BAD | (2<<16)); e::exit(1); } };
    let pg = base as *mut u8;

    // Read big.dat (20000 bytes, multi-block) and a.txt (small, fragment).
    match read_file(pg, b"/big.dat") {
        Some((len, h)) => { e::log(0xDE60 | ((len as u64) << 16)); e::log(0xDE70 | ((h & 0xffff) << 16)); }
        None => { e::log(BAD | (3<<16)); }
    }
    match read_file(pg, b"/a.txt") {
        Some((len, h)) => { e::log(0xDE62 | ((len as u64) << 16)); e::log(0xDE71 | ((h & 0xffff) << 16)); }
        None => { e::log(BAD | (4<<16)); }
    }
    match read_file(pg, b"/sub/c.txt") {
        Some((len, h)) => { e::log(0xDE64 | ((len as u64) << 16)); e::log(0xDE72 | ((h & 0xffff) << 16)); }
        None => { e::log(BAD | (5<<16)); }
    }
    e::log(OK);
    e::exit(0)
}
