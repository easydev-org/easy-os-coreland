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

use easyrt as e;

static mut ARCH_BASE: usize = 0;
static mut ARCH_LEN: usize = 0;

const UP: u64 = 0xB001;
const DONE: u64 = 0xB0D0;

#[inline]
// SAFETY: access into a kernel-provided shared page the caller owns/maps.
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
/// CPIO (newc) record walker for the boot archive. The kernel hands us a region
/// laid out as [u64 module_size][archive bytes]; the archive is a standard CPIO
/// initramfs (same as Linux/seL4). We walk records to extract files — no
/// filesystem, no on-disk tables.
const MAGIC_NEWC: &[u8; 6] = b"070701";

fn strip_slash(b: &[u8]) -> &[u8] { if !b.is_empty() && b[0] == b'/' { &b[1..] } else { b } }
fn align4b(n: usize) -> usize { (n + 3) & !3 }

fn fs_find(want: &[u8]) -> Option<(*const u8, usize)> {
    let d = arch();
    if d.len() < 110 || &d[0..6] != MAGIC_NEWC { return None; }
    let mut off = 0usize;
    loop {
        if off + 110 > d.len() { return None; }
        if &d[off..off + 6] != MAGIC_NEWC { return None; }
        let filesize = hex8(d, off + 54)?;
        let namesize = hex8(d, off + 94)?;
        let name_off = off + 110;
        if name_off + namesize > d.len() { return None; }
        let raw = &d[name_off..name_off + namesize];
        let mut nl = raw.len();
        while nl > 0 && raw[nl - 1] == 0 { nl -= 1; }
        let name = &raw[..nl];
        let data_off = align4b(name_off + namesize);
        let eq = name == want || strip_slash(name) == strip_slash(want);
        if eq {
            if data_off + filesize > d.len() { return None; }
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            return Some((unsafe { d.as_ptr().add(data_off) }, filesize));
        }
        if name == b"TRAILER!!!" { return None; }
        off = align4b(data_off + filesize);
    }
}

#[inline]
fn r64(p: *const u8, off: usize) -> u64 {
    // SAFETY: caller passes a pointer into a mapped archive/region; read 8 LE bytes.
    e::rd_u64(e::slice_at(p as usize, off + 8), off)
}

fn load(name: &[u8]) -> Option<&'static [u8]> {
    let (p, n) = fs_find(name)?;
    Some(e::slice_at(p as usize, n))
}

/// Bootstrap endpoint order (nth cap of kind Endpoint granted by the kernel).
/// NO numeric endpoint ids are used for IPC; these indices only select which of
/// the kernel-granted Endpoint OBJECT caps to forward.
// These index BOOTINIT'S OWN kernel-granted endpoint caps (the bootstrap order
// the kernel mints them in), NOT a child's view. A child (sqfs/init) indexes the
// caps bootinit FORWARDS to it (see manifest::endpoint::{FS_*,INIT_*}); those are
// a different index space. Keep bootinit's source order explicit and documented.
const EP_BLK_REQ: usize = 0; // kernel bootstrap order: blk_req
const EP_BLK_REP: usize = 1; //                         blk_rep
const EP_FS_OPEN: usize = 2; //                         fs OPEN-session ep (per-client sessions)
const EP_CTL: usize     = 4; //                         init ctl

/// Grant child `t` the endpoint cap at bootstrap order `nth`, TAGGED with the
/// service-side NAME `name` (from `manifest::endpoint::*`), so the receiver resolves
/// it with `e::endpoint_named(name)` — independent of grant order.
fn grant_ep_named(t: usize, nth: usize, name: &[u8], rights: u8) {
    if let Some(slot) = e::find_cap_nth(e::CAP_ENDPOINT, nth) {
        let _ = e::cap_mint_at(slot, t, e::named_slot(name), rights, 0);
    }
}

/// Discover a virtio-mmio device by device id; returns the slot index.
fn find_dev(want: u32) -> Option<u64> {
    let mut i = 0u64;
    while i < 32 {
        if let Some(dev) = e::platform_device(i) {
            if let Some(v) = e::device_map(dev) {
                // SAFETY: volatile MMIO access to a kernel-mapped device register window.
                let magic = unsafe { core::ptr::read_volatile(v as *const u32) };
                if magic == 0x7472_6976 {
                    // SAFETY: volatile MMIO access to a kernel-mapped device register window.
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
fn w64_pg(p: *mut u8, off: usize, v: u64) {
    // Caller passes a writable mapped page; write 8 LE bytes at off.
    e::wr_u64(e::slice_at_mut(p as usize, off + 8), off, v);
}
#[inline]
fn rd64(p: *const u8, off: usize) -> u64 {
    // Caller passes a mapped page; read 8 LE bytes at off.
    e::rd_u64(e::slice_at(p as usize, off + 8), off)
}
/// Walk a manifest buffer at `base`, returning its byte length (end offset).
/// (The boot path uses the manifest's own byte length directly; this corrected
/// v2 walker is kept as a reference/utility and defensive cross-check.)
#[allow(dead_code)]
fn manifest_scan_len(base: usize) -> usize {
    let p = base as *const u8;
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    let n = unsafe { rd64(p, 16) } as usize;
    let mut off = 24usize;
    for _ in 0..n {
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        let nl = unsafe { rd64(p, off) } as usize; off += 8;
        off += (nl + 7) & !7;
        // v2: a separate path_len + path field follows the name (v1 lacked it; the
        // old v1-layout walk misread every record after the first, produced a huge
        // length and made callers read past the region -> user #PF).
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        let pl = unsafe { rd64(p, off) } as usize; off += 8;
        off += (pl + 7) & !7;
        off += 8 + 8; // need + flags
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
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
    // Kernel lays the region out as [u64 module_size][archive bytes].
    let size = r64(va as *const u8, 0) as usize;
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    unsafe { ARCH_BASE = va + 8; ARCH_LEN = size; }

    // 2) Bootstrap: block driver + filesystem server (needed before any VFS).
    let mut fs_dpage: Option<usize> = None;
    if let (Some(bsl), Some(blk_img)) = (find_dev(2), load(b"bin/blk").or_else(|| load(b"/bin/blk"))) {
        if let Some(t) = e::spawn_suspended(blk_img) {
            let q = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
            // blk-data: a contiguous 256 KiB SharedRegion (64 frames) so the block
            // driver can DMA a whole squashfs block (<=128 KiB) into shared memory in
            // ONE request, and sqfs inflates in place. (Was a single 4 KiB page.)
            const DMA_PAGES: u64 = 64;
            let d = e::untyped_create(DMA_PAGES)
                .and_then(|u| e::region_create_from_untyped(u, 0, DMA_PAGES));
            if let (Some(q), Some(d)) = (q, d) {
                if let Some(dev) = e::platform_device(bsl) { let _ = e::cap_mint_at(dev, t, e::named_slot(b"blk-device"), e::CAP_READ | e::CAP_WRITE, 0); }
                let _ = e::cap_mint_at(q, t, e::named_slot(b"blk-queue"), e::CAP_READ | e::CAP_WRITE, 0);
                let _ = e::cap_mint_at(d, t, e::named_slot(b"blk-data"), e::CAP_READ | e::CAP_WRITE, 0);
                grant_ep_named(t, EP_BLK_REQ, manifest::endpoint::BLK_REQ, e::CAP_RECV);
                grant_ep_named(t, EP_BLK_REP, manifest::endpoint::BLK_REP, e::CAP_SEND);
                let _ = e::start_task(t);
                if let Some(fs_img) = load(b"bin/sqfs").or_else(|| load(b"/bin/sqfs")) {
                    if let Some(ft) = e::spawn_suspended(fs_img) {
                        let _ = e::cap_mint_at(d, ft, e::named_slot(b"blk-data"), e::CAP_READ | e::CAP_WRITE, 0);
                        grant_ep_named(ft, EP_FS_OPEN, manifest::endpoint::FS_REQ, e::CAP_RECV);
                        grant_ep_named(ft, EP_BLK_REQ, manifest::endpoint::FS_BLK_REQ, e::CAP_SEND);
                        grant_ep_named(ft, EP_BLK_REP, manifest::endpoint::FS_BLK_REP, e::CAP_RECV);
                        let _ = e::start_task(ft);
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
    let mut live_region: Option<usize> = None; // init's manifest region (shared READ-ONLY with switchctl)
    if let (Some(init_img), Some(manifest)) = (
        load(b"bin/init").or_else(|| load(b"/bin/init")),
        load(b"etc/manifest").or_else(|| load(b"/etc/manifest")),
    ) {
        let mlen = manifest.len();
        let mpages = (mlen + 4095) / 4096;
        if let Some(mu) = e::untyped_create(mpages as u64) {
            if let Some(mr) = e::region_create_from_untyped(mu, 0, mpages as u64) {
                if let Some(mva) = e::region_map(mr) {
                    // SAFETY: access into a kernel-provided shared page the caller owns/maps.
                    unsafe { core::ptr::copy_nonoverlapping(manifest.as_ptr(), mva as *mut u8, mlen); }
                    if let Some(it) = e::spawn_suspended(init_img) {
                        let _ = e::cap_mint_at(mr, it, e::named_slot(b"manifest-region"), e::CAP_READ | e::CAP_WRITE, 0);
                        // init is the SOLE owner of the fs channel and may forward
                        // the data page + endpoints to a serialized self-test client,
                        // so it needs GRANT on them (seL4 delegation rule).
                        if let Some(dp) = fs_dpage { let _ = e::cap_mint_at(dp, it, e::named_slot(b"blk-data"), e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, 0); }
                        grant_ep_named(it, EP_FS_OPEN, manifest::endpoint::INIT_FS_REQ, e::CAP_SEND | e::CAP_GRANT);
                        grant_ep_named(it, EP_CTL, manifest::endpoint::INIT_CTL, e::CAP_RECV | e::CAP_SEND | e::CAP_GRANT); // init listens here; SEND+GRANT lets init forward a SEND cap to zone-admin services
                        let _ = e::start_task(it);
                        e::log(0xB0D2);
                        switch_handle = Some((mva, mr, it, mlen));
                        live_region = Some(mr);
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
    // The gen-2 "switch" demo is OPT-IN: only run it when the boot image ships
    // /etc/switch. Running it unconditionally polluted every boot with demo
    // reconcile traffic (repeated region creation -> region-id exhaustion -> a
    // stray user #PF in switchctl) even for plain net/fetch boots.
    let want_switch = load(b"etc/switch").or_else(|| load(b"/etc/switch")).is_some();
    if let Some((mva, _mr, it, gen1_len)) = switch_handle.filter(|_| want_switch) {
        // gen1_len is the EXACT byte length the manifest was published with (mlen),
        // not a re-derived walk — avoids any over-read past the region.
        // Control page carrying the staged gen-2 manifest.
        let ctl = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
        if let Some(ctl) = ctl {
            if let Some(cva) = e::map_shared(ctl) {
                // Copy gen1 into the control page, then append the /bin/hello service.
                // SAFETY: access into a kernel-provided shared page the caller owns/maps.
                unsafe { core::ptr::copy_nonoverlapping(mva as *const u8, cva as *mut u8, gen1_len); }
                let newname = b"/bin/hello";
                let npad = (newname.len() + 7) & !7usize;
                let mut rec = [0u8; 96];
                let mut rl = 0usize;
                // manifest record (v0.1): [name_len][name pad8][path_len][path pad8][need][flags]
                // [n_ifaces=0][elf_len=PATH_MARKER]  (explicit empty iface list).
                w64(&mut rec, 0, newname.len() as u64); rl += 8;
                for (k, &b) in newname.iter().enumerate() { rec[rl + k] = b; }
                rl += npad;
                w64(&mut rec, rl, newname.len() as u64); rl += 8; // path_len (== name)
                for (k, &b) in newname.iter().enumerate() { rec[rl + k] = b; }
                rl += npad;                                        // path pad8
                w64(&mut rec, rl, 0); rl += 8; // need
                w64(&mut rec, rl, 0); rl += 8; // flags (task)
                w64(&mut rec, rl, 0); rl += 8; // n_ifaces = 0
                w64(&mut rec, rl, u64::MAX); rl += 8; // elf_len = PATH_MARKER
                let cp = cva as *mut u8;
                // SAFETY: single-threaded no_std static or kernel-mapped memory access.
                unsafe {
                    core::ptr::copy_nonoverlapping(rec.as_ptr(), cp.add(gen1_len), rl);
                    let cnt = rd64(cp, 16) + 1;
                    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
                    w64_pg(cp, 16, cnt);
                }
            }
            // Give init the control page as its SP#1 (so it can stage on SWITCH).
            let _ = e::cap_mint_at(ctl, it, e::named_slot(b"manifest-ctl"), e::CAP_READ | e::CAP_WRITE, 0);
            // Spawn the switchctl CLI: it needs ep95 SEND, the control page
            // (manifest-ctl), a READ-ONLY view of init's live manifest region
            // (live-manifest, for diffing), and the fs OPEN endpoint + control
            // page so it can read a target manifest from the VFS.
            if let Some(cli) = load(b"bin/switchctl").or_else(|| load(b"/bin/switchctl")) {
                if let Some(ct) = e::spawn_suspended(cli) {
                    let _ = e::cap_mint_at(ctl, ct, e::named_slot(b"manifest-ctl"), e::CAP_READ | e::CAP_WRITE, 0);
                    if let Some(lr) = live_region {
                        let _ = e::cap_mint_at(lr, ct, e::named_slot(b"live-manifest"), e::CAP_READ, 0);
                    }
                    grant_ep_named(ct, EP_CTL, manifest::endpoint::CTL, e::CAP_SEND);
                    grant_ep_named(ct, EP_FS_OPEN, b"fs-open-send", e::CAP_SEND);
                    // Optional argv from /etc/switch.argv (whitespace-separated).
                    let mut argv_store: [[u8; 96]; 8] = [[0u8; 96]; 8];
                    let mut argn = [0usize; 8];
                    let mut nargs = 0usize;
                    if let Some(conf) = load(b"etc/switch.argv").or_else(|| load(b"/etc/switch.argv")) {
                        let mut i = 0usize;
                        while i < conf.len() && nargs < 8 {
                            while i < conf.len() && (conf[i] == b' ' || conf[i] == b'\n' || conf[i] == b'\t' || conf[i] == b'\r') { i += 1; }
                            if i >= conf.len() { break; }
                            let st = i;
                            while i < conf.len() && conf[i] != b' ' && conf[i] != b'\n' && conf[i] != b'\t' && conf[i] != b'\r' { i += 1; }
                            let l = core::cmp::min(i - st, 96);
                            argv_store[nargs][..l].copy_from_slice(&conf[st..st + l]);
                            argn[nargs] = l;
                            nargs += 1;
                        }
                    }
                    let mut argrefs: [&[u8]; 8] = [b""; 8];
                    for k in 0..nargs { argrefs[k] = &argv_store[k][..argn[k]]; }
                    if let Some(sp) = e::build_startup_page(&argrefs[..nargs], &[], &[]) {
                        let _ = e::map_into(ct, sp, e::STARTUP_VA);
                    }
                    let _ = e::start_task(ct);
                    e::log(0xB0D3); // switchctl (CLI) spawned
                }
            }
        }
    }

    e::log(0xB0D1); // root task bring-up done
    loop { e::yield_now(); }
}
