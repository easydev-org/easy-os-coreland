//! bootinit_rs — the ROOT TASK (seL4 "rootserver" model).
//!
//! The kernel spawns exactly ONE task: this one. It hands over the boot cpio
//! archive as a SharedRegion and gets out of the way. This root task does the
//! MINIMAL bootstrap needed to reach a filesystem, then hands control to the
//! DECLARATIVE init (bin/init), which reads /etc/manifest and spawns the rest of
//! the services from the rootfs via the VFS.
//!
//! Layering (Linux initramfs + systemd, seL4 rootserver + capdl-loader):
//!   kernel -> root task (this): mount storage + fs  [bootstrap, unavoidable]
//!   root task -> init:  declarative services from manifest [configuration-driven]
//!
//! Cap layout: SharedRegion#0 = the boot cpio archive (granted by the kernel).
//! Everything else this task mints itself.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

static mut ARCH_BASE: usize = 0;
static mut ARCH_LEN: usize = 0;

const UP: u64 = 0xB001;
const DONE: u64 = 0xB0D0;

#[inline]
fn arch() -> &'static [u8] { unsafe { core::slice::from_raw_parts(ARCH_BASE as *const u8, ARCH_LEN) } }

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

/// Find a regular file by exact name in the mapped cpio archive. Walks the whole
/// archive each call (small archives); bounds-checked.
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

/// Grant child `t` the endpoint cap for numeric `ep` with `rights`.
fn grant_ep(t: usize, ep: u64, rights: u8) {
    if let Some(slot) = e::cap_find(e::CAP_ENDPOINT, ep) {
        let _ = e::cap_copy(slot as usize, t, rights);
    }
}

/// Discover a virtio-mmio device by device id; returns the slot index.
fn find_dev(want: u32) -> Option<u64> {
    let mut i = 0u64;
    while i < 32 {
        if let Some(dev) = e::platform_device(i) {
            if let Some(v) = e::device_map(dev) {
                let magic = unsafe { core::ptr::read_volatile(v as *const u32) };
                if magic == 0x7472_6976 {
                    let id = unsafe { core::ptr::read_volatile((v + 8) as *const u32) };
                    if id == want { return Some(i); }
                }
            }
        }
        i += 1;
    }
    None
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);

    // 1) Map the boot archive region (granted by the kernel as the first region).
    let rslot = match e::find_region() { Some(s) => s, None => { e::log(0xB0E1); e::exit(1) } };
    let va = match e::region_map(rslot) { Some(v) => v, None => { e::log(0xB0E2); e::exit(1) } };
    unsafe { ARCH_BASE = va; ARCH_LEN = 1024 * 1024; }

    // 2) Bootstrap: block driver + filesystem server (needed before any VFS).
    let mut fs_dpage: Option<usize> = None;
    if let (Some(bsl), Some(blk_img)) = (find_dev(2), load(b"bin/blk").or_else(|| load(b"/bin/blk"))) {
        if let Some(t) = e::spawn(blk_img) {
            let q = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
            let d = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
            if let (Some(q), Some(d)) = (q, d) {
                if let Some(dev) = e::platform_device(bsl) { let _ = e::cap_copy(dev, t, e::CAP_READ | e::CAP_WRITE); }
                let _ = e::cap_copy(q, t, e::CAP_READ | e::CAP_WRITE);
                let _ = e::cap_copy(d, t, e::CAP_READ | e::CAP_WRITE);
                grant_ep(t, 60, e::CAP_RECV);
                grant_ep(t, 61, e::CAP_SEND);
                if let Some(fs_img) = load(b"bin/fs").or_else(|| load(b"/bin/fs")) {
                    if let Some(ft) = e::spawn(fs_img) {
                        let _ = e::cap_copy(d, ft, e::CAP_READ | e::CAP_WRITE);
                        grant_ep(ft, 50, e::CAP_RECV);
                        grant_ep(ft, 51, e::CAP_SEND);
                        grant_ep(ft, 60, e::CAP_SEND);
                        grant_ep(ft, 61, e::CAP_RECV);
                        fs_dpage = Some(d);
                        e::log(DONE); // bootstrap fs up
                    }
                }
            }
        }
    }

    // 3) Declarative init: publish /etc/manifest into a region, spawn bin/init, and
    // hand it the manifest region + the fs data page + fs endpoints. init reads the
    // manifest and spawns all remaining services FROM THE ROOTFS via the VFS.
    if let (Some(init_img), Some(manifest)) = (
        load(b"bin/init").or_else(|| load(b"/bin/init")),
        load(b"etc/manifest").or_else(|| load(b"/etc/manifest")),
    ) {
        let mlen = manifest.len();
        let mpages = (mlen + 4095) / 4096;
        let mut spawned = false;
        if let Some(mu) = e::untyped_create(mpages as u64) {
            if let Some(mr) = e::region_create_from_untyped(mu, 0, mpages as u64) {
                if let Some(mva) = e::region_map(mr) {
                    unsafe { core::ptr::copy_nonoverlapping(manifest.as_ptr(), mva as *mut u8, mlen); }
                    if let Some(it) = e::spawn(init_img) {
                        let _ = e::cap_copy(mr, it, e::CAP_READ | e::CAP_WRITE); // manifest (CAP_REGION#0)
                        if let Some(dp) = fs_dpage { let _ = e::cap_copy(dp, it, e::CAP_READ | e::CAP_WRITE); }
                        grant_ep(it, 50, e::CAP_SEND);
                        grant_ep(it, 51, e::CAP_RECV);
                        e::log(0xB0D2); // declarative init spawned
                        spawned = true;
                    }
                }
            }
        }
        let _ = spawned;
    }

    e::log(0xB0D1); // root task bring-up done
    loop { e::yield_now(); }
}
