//! sqboot — minimal root task for testing the squashfs server in isolation.
//! Loads (from its own boot archive = easyfs) /bin/blk, /bin/sqfs, /bin/sqtest,
//! wires blk<->sqfs endpoints + a shared data page, runs sqtest, waits.
//! Disk device = the squashfs image (qemu -drive). This proves sqfs_rs reads a
//! genuine mksquashfs image, independent of the product init/easyfs chain.
#![no_std]
#![no_main]
#![allow(unsafe_code)]
use easyrt as e;

const FS_TABLE: usize = 16;
const FS_NAME: usize = 48;
const FS_DSEC: usize = 48;
const FS_LEN: usize = 56;
const FS_ENTRY: usize = 64;

static mut ARCH_BASE: usize = 0;
static mut ARCH_LEN: usize = 0;

fn rd64(p: *const u8, off: usize) -> u64 {
    // Caller passes a mapped archive page; read 8 LE bytes.
    e::rd_u64(e::slice_at(p as usize, off + 8), off)
}
fn arch() -> &'static [u8] {
    // SAFETY: single-task boot statics, written once at startup before use.
    let (b, l) = unsafe { (ARCH_BASE, ARCH_LEN) };
    e::slice_at(b, l)
}
fn fs_find(want: &[u8]) -> Option<(*const u8, usize)> {
    let d = arch();
    if d.len() < 512 || &d[0..8] != b"EASYFS03" { return None; }
    let count = rd64(d.as_ptr(), 8) as usize;
    let mut i = 0usize;
    while i < count {
        let off = FS_TABLE + i * FS_ENTRY;
        if off + FS_ENTRY > d.len() { return None; }
        let mut nl = 0usize;
        while nl < FS_NAME && d[off + nl] != 0 { nl += 1; }
        if nl == want.len() && &d[off..off + nl] == want {
            let dsec = rd64(d.as_ptr(), off + FS_DSEC);
            let flen = rd64(d.as_ptr(), off + FS_LEN);
            if flen & (1 << 63) != 0 { return None; }
            let dlen = flen as usize;
            let doff = (dsec as usize) * 512;
            if doff + dlen > d.len() { return None; }
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            return Some((unsafe { d.as_ptr().add(doff) }, dlen));
        }
        i += 1;
    }
    None
}
fn load(n: &[u8]) -> Option<&'static [u8]> {
    // try as given, then with a leading '/'
    if let Some((p, l)) = fs_find(n) { return Some(e::slice_at(p as usize, l)); }
    let mut buf = [0u8; 64];
    buf[0] = b'/';
    let m = core::cmp::min(n.len(), 63);
    buf[1..1 + m].copy_from_slice(&n[..m]);
    let sl = &buf[..1 + m];
    // 'sl' is a slice of a local; fs_find borrows it only during the call.
    if let Some((p, l)) = fs_find(sl) { return Some(e::slice_at(p as usize, l)); }
    None
}
fn find_dev(want: u32) -> Option<u64> {
    let mut i = 0u64;
    while i < 32 {
        if let Some(dev) = e::platform_device(i) {
            if let Some(v) = e::device_map(dev) {
                let magic = e::volatile_read_u32(v, 0);
                if magic == 0x7472_6976 {
                    let id = e::volatile_read_u32(v, 8);
                    if id == want { return Some(i); }
                }
            }
        }
        i += 1;
    }
    None
}
fn grant_ep(t: usize, ep: u64, rights: u8) {
    if let Some(slot) = e::cap_find(e::CAP_ENDPOINT, ep) { let _ = e::cap_copy(slot as usize, t, rights); }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(0x5B01); // sqboot up
    let rslot = match e::find_region() { Some(s) => s, None => { e::log(0x5B02); e::exit(1); } };
    let va = match e::region_map(rslot) { Some(v) => v, None => { e::log(0x5B03); e::exit(1); } };
    // archive length: scan table
    // SAFETY: single-task boot statics written once at startup.
    unsafe { ARCH_BASE = va; ARCH_LEN = 0; }
    {
        // compute arch len like bootinit does (scan table)
        let p = va as *const u8;
        if e::slice_at(p as usize, 8) == b"EASYFS03" {
            let n = (rd64(p, 8) as usize).min(64);
            let mut mx = FS_TABLE + n * FS_ENTRY;
            for i in 0..n {
                let off = FS_TABLE + i * FS_ENTRY;
                let ds = rd64(p, off + FS_DSEC);
                let ln = rd64(p, off + FS_LEN);
                if ln & (1 << 63) == 0 {
                    let end = (ds as usize) * 512 + ln as usize;
                    if end > mx { mx = end; }
                }
            }
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            unsafe { ARCH_LEN = (mx + 511) & !511; }
        }
    }

    let bsl = match find_dev(2) { Some(b) => b, None => { e::log(0x5B04); e::exit(1); } };
    let blk_img = match load(b"bin/blk") { Some(x) => x, None => { e::log(0x5B05); e::exit(1); } };
    let blk = match e::spawn(blk_img) { Some(t) => t, None => { e::log(0x5B06); e::exit(1); } };
    let q = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT).unwrap();
    let d = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT).unwrap();
    if let Some(dev) = e::platform_device(bsl) { let _ = e::cap_copy(dev, blk, e::CAP_READ | e::CAP_WRITE); }
    let _ = e::cap_copy(q, blk, e::CAP_READ | e::CAP_WRITE);
    let _ = e::cap_copy(d, blk, e::CAP_READ | e::CAP_WRITE);
    grant_ep(blk, 60, e::CAP_RECV);
    grant_ep(blk, 61, e::CAP_SEND);

    let sqfs_img = match load(b"bin/sqfs") { Some(x) => x, None => { e::log(0x5B07); e::exit(1); } };
    let sqfs = match e::spawn(sqfs_img) { Some(t) => t, None => { e::log(0x5B08); e::exit(1); } };
    let _ = e::cap_copy(d, sqfs, e::CAP_READ | e::CAP_WRITE);
    grant_ep(sqfs, 50, e::CAP_RECV);
    grant_ep(sqfs, 51, e::CAP_SEND);
    grant_ep(sqfs, 60, e::CAP_SEND);
    grant_ep(sqfs, 61, e::CAP_RECV);
    e::log(0x5B09); // fs up

    let t_img = match load(b"bin/sqtest") { Some(x) => x, None => { e::log(0x5B0A); e::exit(1); } };
    let t = match e::spawn(t_img) { Some(t) => t, None => { e::log(0x5B0B); e::exit(1); } };
    let _ = e::cap_copy(d, t, e::CAP_READ | e::CAP_WRITE);
    grant_ep(t, 50, e::CAP_SEND);
    grant_ep(t, 51, e::CAP_RECV);
    e::log(0x5B0C);
    let _ = e::wait(t);
    e::log(0x5B0D); // done
    e::exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
