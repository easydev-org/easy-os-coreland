//! sqtest_rs — reads files from the squashfs server (sqfs_rs) over ep50/51 and
//! logs a checksum, to prove the reader is byte-correct against `unsquashfs`.
//! Protocol (same shape as easyfs): PATH_OPEN(-10) path@1024 -> (len<<16)|1;
//! READ_CHUNK(-11) chunk@1288 -> n bytes at page[512..].
//! Uses easyrt's SharedPage + safe LE codecs (no raw pointers / unsafe).
#![no_std]
#![no_main]
#![deny(unsafe_code)] // enforced: no unsafe in this server (entry-point no_mangle excepted)
use easyrt as e;

const FS_REQ: u64 = 50;
const FS_REP: u64 = 51;
const P_PATH: usize = 1024;
const P_CHUNK: usize = 1288;
const P_DATA: usize = 512;

const OK: u64 = 0xDE50;
const BAD: u64 = 0xDE5F;

fn read_file(page: &mut e::SharedPage, path: &[u8]) -> Option<(u32, u64)> {
    e::wr_cstr(page.as_mut_slice(), P_PATH, path);
    e::send(FS_REQ, 0u64.wrapping_sub(10));
    let rep = e::recv(FS_REP);
    if rep == 0 { return None; }
    let len = (rep >> 16) as usize;
    let mut h: u64 = 1469598103934665603; // FNV-1a
    let mut got = 0usize;
    let mut chunk = 0usize;
    while got < len {
        e::wr_u64(page.as_mut_slice(), P_CHUNK, chunk as u64);
        e::send(FS_REQ, 0u64.wrapping_sub(11));
        let n = e::recv(FS_REP) as usize;
        if n == 0 { break; }
        for k in 0..n {
            let b = e::rd_u8(page.as_slice(), P_DATA + k);
            h ^= b as u64; h = h.wrapping_mul(1099511628211);
        }
        got += n;
        chunk += 1;
    }
    Some((len as u32, h))
}

#[allow(unsafe_code)] // scoped: only for the #[no_mangle] entry symbol
#[no_mangle]
pub extern "C" fn _start() -> ! {
    let slot = match e::find_cap_kind(e::CAP_SHAREDPAGE) { Some(s) => s, None => { e::log(BAD | (1<<16)); e::exit(1); } };
    let mut page = match e::SharedPage::map(slot, 4096) { Some(p) => p, None => { e::log(BAD | (2<<16)); e::exit(1); } };

    match read_file(&mut page, b"/big.dat") {
        Some((len, h)) => { e::log(0xDE60 | ((len as u64) << 16)); e::log(0xDE70 | ((h & 0xffff) << 16)); }
        None => { e::log(BAD | (3<<16)); }
    }
    match read_file(&mut page, b"/a.txt") {
        Some((len, h)) => { e::log(0xDE62 | ((len as u64) << 16)); e::log(0xDE71 | ((h & 0xffff) << 16)); }
        None => { e::log(BAD | (4<<16)); }
    }
    match read_file(&mut page, b"/sub/c.txt") {
        Some((len, h)) => { e::log(0xDE64 | ((len as u64) << 16)); e::log(0xDE72 | ((h & 0xffff) << 16)); }
        None => { e::log(BAD | (5<<16)); }
    }
    e::log(OK);
    e::exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
