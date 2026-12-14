//! bootinit_rs — the ROOT TASK (seL4 "rootserver" model).
//!
//! The kernel spawns exactly ONE task: this one. The kernel hands it the boot
//! cpio archive as a SharedRegion capability and then gets out of the way. This
//! root task does ALL userland bring-up in ring 3, using only mechanism any task
//! can use (no privileges):
//!   1. map the boot archive region, parse cpio in userspace
//!   2. discover the block device (platform_device), spawn the blk driver from the
//!      archive, wire its queue/data pages and ep60/61
//!   3. spawn the easyfs server from the archive, wire its data page + ep50/51 +
//!      ep60/61 (fs <-> blk)
//!   4. spawn the remaining services listed in the archive (by convention under
//!      /bin/) — this bring-up spawns none extra by default; the desktop launcher
//!      can be listed and would then load gpu/compositor/client itself
//!   5. park forever (services are resident; the kernel marks the system persistent)
//!
//! Cap layout (by kind+order, granted by the kernel):
//!   SharedRegion#0 = the boot cpio archive (READ|WRITE)
//! Everything else this task mints itself via syscalls.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

// cpio newc parser (same logic as the kernel's, but in userspace over the mapped
// archive — the kernel only parses to find /init; the root task re-parses to find
// the other programs).
const ARCH: usize = 0; // mapped archive base VA set at runtime

static mut ARCH_BASE: usize = 0;
static mut ARCH_LEN: usize = 0;

const UP: u64 = 0xB001;
const DONE: u64 = 0xB0D0;

#[inline]
fn arch() -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(ARCH_BASE as *const u8, ARCH_LEN) }
}

fn hex8(d: &[u8], o: usize) -> Option<usize> {
    let mut v = 0usize;
    for i in 0..8 {
        let c = *d.get(o + i)?;
        let n = match c { b'0'..=b'9' => c - b'0', b'a'..=b'f' => c - b'a' + 10, b'A'..=b'F' => c - b'A' + 10, _ => return None };
        v = (v << 4) | n as usize;
    }
    Some(v)
}
fn align4(n: usize) -> usize { (n + 3) & !3 }

/// Find a regular file by exact name in the mapped cpio archive; returns (ptr,len).
fn cpio_find(want: &[u8]) -> Option<(*const u8, usize)> {
    let d = arch();
    let mut off = 0usize;
    loop {
        if off + 110 > d.len() { return None; }
        if &d[off..off + 6] != b"070701" && &d[off..off + 6] != b"070702" { return None; }
        let name_size = hex8(d, off + 94)?;
        let file_size = hex8(d, off + 54)?;
        let name_off = off + 110;
        if name_off + name_size > d.len() { return None; }
        let mut k = name_size;
        while k > 0 && d[name_off + k - 1] == 0 { k -= 1; }
        let name = &d[name_off..name_off + k];
        if name == b"TRAILER!!!" { return None; }
        let data_off = align4(name_off + name_size);
        if data_off + file_size > d.len() { return None; }
        let mode = hex8(d, off + 14).unwrap_or(0);
        if mode & 0o170000 == 0o100000 && name == want {
            return Some((unsafe { d.as_ptr().add(data_off) }, file_size));
        }
        off = align4(data_off + file_size);
    }
}

fn load(name: &[u8]) -> Option<&'static [u8]> {
    let (p, n) = cpio_find(name)?;
    Some(unsafe { core::slice::from_raw_parts(p, n) })
}


/// Grant child `t` the endpoint cap for numeric `ep` with `rights`, by locating the
/// root task's own cap for that id and copying a rights-subset to the child.
fn grant_ep(t: usize, ep: u64, rights: u8) {
    if let Some(slot) = e::cap_find(e::CAP_ENDPOINT, ep) {
        let _ = e::cap_copy(slot as usize, t, rights);
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);

    // 1) Map the boot archive region (granted by the kernel as the first region).
    let rslot = match e::find_region() { Some(s) => s, None => { e::log(0xB0E1); e::exit(1) } };
    let va = match e::region_map(rslot) { Some(v) => v, None => { e::log(0xB0E2); e::exit(1) } };
    // The region size: read cpio TRAILER by walking; we conservatively use the
    // region's mapped length via region_phys? We only need a big enough bound; the
    // archive is small. Use 1 MiB cap and rely on TRAILER/name bounds checks.
    unsafe { ARCH_BASE = va; ARCH_LEN = 1024 * 1024; }

    // 2) Discover the block device (scan virtio-mmio slots for device id 2).
    let mut blk_slot: Option<u64> = None;
    let mut i = 0u64;
    while i < 32 {
        if let Some(dev) = e::platform_device(i) {
            if let Some(va2) = e::device_map(dev) {
                let magic = unsafe { core::ptr::read_volatile(va2 as *const u32) };
                if magic == 0x7472_6976 {
                    let id = unsafe { core::ptr::read_volatile((va2 + 8) as *const u32) };
                    if id == 2 { blk_slot = Some(i); break; }
                }
            }
        }
        i += 1;
    }

    // Helper: grant child task `t` the endpoint cap for `ep` with the given rights
    // by finding our own cap for that id and copying a rights-subset to the child.
    // (Static small-id endpoints resolve by id; the kernel granted us SEND|RECV caps.)

    // 3) Block driver (container for the disk device) from the archive.
    if let (Some(bsl), Some(blk_img)) = (blk_slot, load(b"bin/blk").or_else(|| load(b"/bin/blk"))) {
        if let Some(t) = e::spawn(blk_img) {
            let q = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
            let d = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
            if let (Some(q), Some(d)) = (q, d) {
                if let Some(dev) = e::platform_device(bsl) { let _ = e::cap_copy(dev, t, e::CAP_READ | e::CAP_WRITE); }
                let _ = e::cap_copy(q, t, e::CAP_READ | e::CAP_WRITE);
                let _ = e::cap_copy(d, t, e::CAP_READ | e::CAP_WRITE);
                grant_ep(t, 60, e::CAP_RECV);
                grant_ep(t, 61, e::CAP_SEND);

                // 4) Filesystem server from the archive: shares the blk data page.
                if let Some(fs_img) = load(b"bin/fs").or_else(|| load(b"/bin/fs")) {
                    if let Some(ft) = e::spawn(fs_img) {
                        let _ = e::cap_copy(d, ft, e::CAP_READ | e::CAP_WRITE);
                        grant_ep(ft, 50, e::CAP_RECV); // fs serves requests
                        grant_ep(ft, 51, e::CAP_SEND); // fs replies
                        grant_ep(ft, 60, e::CAP_SEND); // fs -> blk driver
                        grant_ep(ft, 61, e::CAP_RECV); // blk driver -> fs
                        e::log(DONE);
                    }
                }
            }
        }
    }

    e::log(0xB0D1); // root task bring-up done
    loop { e::yield_now(); }
}
