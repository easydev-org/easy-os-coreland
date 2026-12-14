//! bootinit_rs — the ROOT TASK (seL4 "rootserver" model).
//!
//! The kernel spawns exactly ONE task: this one. It hands over the boot easyfs
//! archive as a SharedRegion and gets out of the way. This root task does the
//! MINIMAL bootstrap needed to reach a filesystem, then hands control to the
//! DECLARATIVE init (bin/init), which reads /etc/manifest and spawns the rest of
//! the services from the rootfs via the VFS.
//!
//! Layering (Linux initramfs + systemd, seL4 rootserver + capdl-loader):
//!   kernel -> root task (this): mount storage + fs  [bootstrap, unavoidable]
//!   root task -> init:  declarative services from manifest [configuration-driven]
//!
//! Cap layout: SharedRegion#0 = the boot easyfs archive (granted by the kernel).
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
/// easyfs v3 geometry (see easyfs_rs / mkfs.py): magic@0, count@8, then 64-byte
/// entries { name[48], data_sector@48, length@56 (bit63=dir) }. data_sector is
/// relative to the archive start. The boot initramfs is an easyfs image.
const FS_NAME: usize = 48;
const FS_DSEC: usize = 48;
const FS_LEN: usize = 56;
const FS_ENTRY: usize = 64;
const FS_TABLE: usize = 16;
const FS_DIR: u64 = 1 << 63;

/// Compute the real byte length of the boot archive from its easyfs v3 file
/// table, instead of guessing a fixed size.
///
/// The kernel maps the WHOLE archive region but does not hand root-task the
/// length, so the old code hard-coded ARCH_LEN = 1 MiB. Any file whose data
/// lies past 1 MiB (e.g. /guest/* images, or /etc/manifest written LAST by
/// mkfs.py) was then invisible: fs_find's `doff+dlen > d.len()` guard rejected
/// it and init never spawned.
fn arch_len_from_table(base: usize) -> usize {
    let p = base as *const u8;
    let magic = unsafe { core::slice::from_raw_parts(p, 8) };
    if magic != b"EASYFS03" { return 1024 * 1024; } // not easyfs: keep 1 MiB default
    let count = rd64(p, 8) as usize;
    let n = if count > 64 { 64 } else { count };
    let table_end = FS_TABLE + n * FS_ENTRY;
    let mut max_end = table_end;
    let mut i = 0usize;
    while i < n {
        let off = FS_TABLE + i * FS_ENTRY;
        let dsec = rd64(p, off + FS_DSEC);
        let flen = rd64(p, off + FS_LEN);
        if flen & FS_DIR == 0 {
            let dlen = (flen & !FS_DIR) as usize;
            let end = (dsec as usize) * 512 + dlen;
            if end > max_end { max_end = end; }
        }
        i += 1;
    }
    (max_end + 511) & !511  // round up to a sector
}

/// Find a regular file by exact path in the mapped easyfs archive.
fn fs_find(want: &[u8]) -> Option<(*const u8, usize)> {
    let d = arch();
    if d.len() < 512 || &d[0..8] != b"EASYFS03" { return None; }
    let count = r64(d.as_ptr(), 8) as usize;
    let mut i = 0usize;
    while i < count {
        let off = FS_TABLE + i * FS_ENTRY;
        if off + FS_ENTRY > d.len() { return None; }
        let mut nl = 0usize;
        while nl < FS_NAME && d[off + nl] != 0 { nl += 1; }
        if nl == want.len() && &d[off..off + nl] == want {
            let dsec = r64(d.as_ptr(), off + FS_DSEC);
            let flen = r64(d.as_ptr(), off + FS_LEN);
            if flen & FS_DIR != 0 { return None; }
            let dlen = (flen & !FS_DIR) as usize;
            let doff = (dsec as usize) * 512;
            if doff + dlen > d.len() { return None; }
            return Some((unsafe { d.as_ptr().add(doff) }, dlen));
        }
        i += 1;
    }
    None
}

#[inline]
fn r64(p: *const u8, off: usize) -> u64 {
    let mut v = 0u64; let mut i = 7i32;
    while i >= 0 { v = (v << 8) | unsafe { *p.add(off + i as usize) } as u64; i -= 1; }
    v
}

fn load(name: &[u8]) -> Option<&'static [u8]> {
    let (p, n) = fs_find(name)?;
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


fn w64(buf: &mut [u8], off: usize, v: u64) {
    let mut x = v;
    for i in 0..8usize { buf[off + i] = (x & 0xff) as u8; x >>= 8; }
}
#[inline]
fn w64_unsafe(p: *mut u8, off: usize, v: u64) {
    let mut x = v;
    for i in 0..8usize { unsafe { *p.add(off + i) = (x & 0xff) as u8; } x >>= 8; }
}
#[inline]
fn rd64(p: *const u8, off: usize) -> u64 {
    let mut v = 0u64; let mut i = 7i32;
    while i >= 0 { v = (v << 8) | unsafe { *p.add(off + i as usize) } as u64; i -= 1; }
    v
}
/// Walk a manifest buffer at `base`, returning its byte length (end offset).
/// (The boot path uses the manifest's own byte length directly; this corrected
/// v2 walker is kept as a reference/utility and defensive cross-check.)
#[allow(dead_code)]
fn manifest_scan_len(base: usize) -> usize {
    let p = base as *const u8;
    let n = unsafe { rd64(p, 16) } as usize;
    let mut off = 24usize;
    for _ in 0..n {
        let nl = unsafe { rd64(p, off) } as usize; off += 8;
        off += (nl + 7) & !7;
        // v2: a separate path_len + path field follows the name (v1 lacked it; the
        // old v1-layout walk misread every record after the first, produced a huge
        // length and made callers read past the region -> user #PF).
        let pl = unsafe { rd64(p, off) } as usize; off += 8;
        off += (pl + 7) & !7;
        off += 8 + 8; // need + flags
        let el = unsafe { rd64(p, off) }; off += 8;
        if el != u64::MAX { off += ((el as usize) + 7) & !7; }
    }
    off
}
fn grant_ep_noop() {}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);

    // 1) Map the boot archive region (granted by the kernel as the first region).
    let rslot = match e::find_region() { Some(s) => s, None => { e::log(0xB0E1); e::exit(1) } };
    let va = match e::region_map(rslot) { Some(v) => v, None => { e::log(0xB0E2); e::exit(1) } };
    unsafe { ARCH_BASE = va; ARCH_LEN = arch_len_from_table(va); }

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
                        // NOTE: fstest is spawned by init (the sole owner of the fs
                        // channel) AFTER it has loaded services — never concurrently,
                        // because ep50/51 + the shared data page allow only one client
                        // at a time.
                    }
                }
            }
        }
    }

    // 3) Declarative init: publish /etc/manifest into a region, spawn bin/init, and
    // hand it the manifest region + the fs data page + fs endpoints. init reads the
    // manifest and spawns the services FROM THE ROOTFS via the VFS. init then stays
    // resident as a reconcile supervisor.
    let mut switch_handle: Option<(usize, usize, usize, usize)> = None; // (mva, mr, init_tid, mlen)
    if let (Some(init_img), Some(manifest)) = (
        load(b"bin/init").or_else(|| load(b"/bin/init")),
        load(b"etc/manifest").or_else(|| load(b"/etc/manifest")),
    ) {
        let mlen = manifest.len();
        let mpages = (mlen + 4095) / 4096;
        if let Some(mu) = e::untyped_create(mpages as u64) {
            if let Some(mr) = e::region_create_from_untyped(mu, 0, mpages as u64) {
                if let Some(mva) = e::region_map(mr) {
                    unsafe { core::ptr::copy_nonoverlapping(manifest.as_ptr(), mva as *mut u8, mlen); }
                    if let Some(it) = e::spawn(init_img) {
                        let _ = e::cap_copy(mr, it, e::CAP_READ | e::CAP_WRITE);
                        // init is the SOLE owner of the fs channel and may forward
                        // the data page + endpoints to a serialized self-test client,
                        // so it needs GRANT on them (seL4 delegation rule).
                        if let Some(dp) = fs_dpage { let _ = e::cap_copy(dp, it, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT); }
                        grant_ep(it, 50, e::CAP_SEND | e::CAP_GRANT);
                        grant_ep(it, 51, e::CAP_RECV | e::CAP_GRANT);
                        grant_ep(it, 95, e::CAP_RECV); // init listens here for RECONCILE (switch)
                        e::log(0xB0D2);
                        switch_handle = Some((mva, mr, it, mlen));
                    }
                }
            }
        }
    }

    // 3b) The `switch` CLI: stage a NEW generation (gen 2 = gen 1 + /bin/hello)
    // into a control SharedPage, then run the switchctl CLI which drives the
    // resident init via the control protocol (SWITCH then ROLLBACK on ep95). init
    // owns the generation store and applies/rolls back hot — no reboot. This is the
    // NixOS `nixos-rebuild switch` / `--rollback` flow as an external tool.
    if let Some((mva, _mr, it, gen1_len)) = switch_handle {
        // gen1_len is the EXACT byte length the manifest was published with (mlen),
        // not a re-derived walk — avoids any over-read past the region.
        // Control page carrying the staged gen-2 manifest.
        let ctl = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
        if let Some(ctl) = ctl {
            if let Some(cva) = e::map_shared(ctl) {
                // Copy gen1 into the control page, then append the /bin/hello service.
                unsafe { core::ptr::copy_nonoverlapping(mva as *const u8, cva as *mut u8, gen1_len); }
                let newname = b"/bin/hello";
                let npad = (newname.len() + 7) & !7usize;
                let mut rec = [0u8; 64];
                let mut rl = 0usize;
                w64(&mut rec, 0, newname.len() as u64); rl += 8;
                for (k, &b) in newname.iter().enumerate() { rec[rl + k] = b; }
                rl += npad;
                w64(&mut rec, rl, 1); rl += 8;
                w64(&mut rec, rl, 0); rl += 8;
                w64(&mut rec, rl, u64::MAX); rl += 8;
                let cp = cva as *mut u8;
                unsafe {
                    core::ptr::copy_nonoverlapping(rec.as_ptr(), cp.add(gen1_len), rl);
                    let cnt = rd64(cp, 16) + 1;
                    w64_unsafe(cp, 16, cnt);
                }
            }
            // Give init the control page as its SP#1 (so it can stage on SWITCH).
            let _ = e::cap_copy(ctl, it, e::CAP_READ | e::CAP_WRITE);
            // Spawn the switchctl CLI: it needs ep95 SEND + the control page (SP#0).
            if let Some(cli) = load(b"bin/switchctl").or_else(|| load(b"/bin/switchctl")) {
                if let Some(ct) = e::spawn(cli) {
                    let _ = e::cap_copy(ctl, ct, e::CAP_READ | e::CAP_WRITE);
                    grant_ep(ct, 95, e::CAP_SEND);
                    e::log(0xB0D3); // switchctl (CLI) spawned
                }
            }
        }
    }

    e::log(0xB0D1); // root task bring-up done
    loop { e::yield_now(); }
}
