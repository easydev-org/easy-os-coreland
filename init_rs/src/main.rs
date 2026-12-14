//! init_rs — the declarative system init (the "systemd + configuration.nix" of
//! easyos, in ring 3).
//!
//! The kernel hands init a **manifest region** (the declarative config, see the
//! `manifest` crate) and capability slots init may distribute. init:
//!   1. parses the manifest (structured: name, needed caps, persist flag, ELF),
//!   2. spawns each service in declaration order,
//!   3. grants each service exactly the capabilities its `need` mask requests
//!      (mapping the abstract kinds to the concrete slots the kernel provided),
//!   4. registers itself as fault supervisor of every service,
//!   5. for **persistent** services (the desktop: compositor/gpu/input) it does
//!      NOT join them — they stay resident; for **tasks** it waits and reaps.
//!
//! All policy is here in ring 3. The kernel only provided the manifest bytes and a
//! few generic capsule slots; it has no knowledge of "desktop" or services.
#![no_std]
#![no_main]
#![allow(unsafe_code)] // init reads raw capsule statics + manifest bytes

use libeasyrt as e;
use manifest::{parse, CapNeed, Service};

// Capability slots the kernel hands init (convention, see the boot code):
//   0 = read-only clock page
//   1 = manifest region (READ|WRITE)
//   2 = framebuffer region (to hand to display services)
//   3 = input event ring (to hand to the compositor)
//   4 = display-ready notification (grant SEND to the compositor)
//   5 = input-ready notification (grant both ends as needed)
//   6 = virtio-gpu device cap (to hand to the gpu driver)
//   7 = virtio-input device cap (to hand to the input driver)
const SLOT_CLOCK: usize = 0;
const SLOT_MANIFEST: usize = 1;
const SLOT_FB_REGION: usize = 2;
const SLOT_INPUT_RING: usize = 3;
const SLOT_DISPLAY_NOTIF: usize = 4;
const SLOT_INPUT_NOTIF: usize = 5;
const SLOT_DEV_GPU: usize = 6;
const SLOT_DEV_INPUT: usize = 7;
const SLOT_DEV_NET: usize = 8;
// Discovered capsule slots (filled in _start, read by grant()).
static mut CAP: [usize; 8] = [0, 2, 3, 4, 5, 6, 7, 8]; // clock, fb, ring, disp, inpnotif, gpu, input, net

const MAX_SVC: usize = manifest::MAX_SERVICES;

/// VFS loader state: a shared page used as the fs protocol buffer + the loaded
/// image; and the fs endpoints init must borrow. Set in `_start` before parsing.
static mut VFS_PAGE: usize = 0;
static mut FS_PAGE_SLOT: i64 = -1; // fs control page cap slot, captured before any self-minted SharedPage
/// Reusable LOAD ARENA: one large region that all service images are bump-loaded
/// into, instead of minting a fresh region per large service. Minting one region
/// per service both grows the object table and walks region VAs forward on every
/// load (several large services -> many mappings -> possible VA/object pressure).
/// One pooled arena keeps loading to a SINGLE mapping regardless of service count.
/// Bump allocation is fine: each image is read once and handed straight to
/// spawn(), which copies it into its own task frames, so the arena slot is never
/// overwritten by a later load (the bump pointer only advances). Falls back to a
/// fresh per-image region if the arena is unavailable or an image would not fit.
static mut LOAD_ARENA: usize = 0;     // base VA (0 = not mapped yet)
static mut LOAD_CUR: usize = 0;       // next free offset
static mut LOAD_END: usize = 0;       // end VA
const LOAD_ARENA_PAGES: u64 = 512;    // 2 MiB: comfortably fits a generation's images

/// Lazily map the reusable load arena (one region for all image loads).
fn ensure_load_arena() -> bool {
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    unsafe {
        if LOAD_ARENA != 0 { return true; }
        let pages = LOAD_ARENA_PAGES;
        let va = match e::untyped_create(pages)
            .and_then(|u| e::region_create_from_untyped(u, 0, pages))
            .and_then(|r| e::region_map(r))
        {
            Some(v) => v as usize,
            None => return false,
        };
        LOAD_ARENA = va;
        LOAD_CUR = va;
        LOAD_END = va + (pages as usize) * 4096;
        true
    }
}
/// Cap slot of the shared client<->compositor endpoint (created once, passed to both).
static mut CLIENT_EP: isize = -1; // -1 = not created (slot 0 is valid!)
static mut NET_REQ: isize = -1; // TCP-terminal request endpoint (client SEND -> netstack RECV)
static mut NET_REP: isize = -1; // TCP-terminal reply endpoint (netstack SEND -> client RECV)
// VMM role resources (created once at init startup, delegated in grant()):
// region#0 = guest RAM (256 MiB, scatter-friendly), region#1 = disk (64 MiB).
static mut VMM_GUEST_REGION: isize = -1;
static mut VMM_DISK_REGION: isize = -1;
const FS_REQ: u64 = 50;
const FS_REP: u64 = 51;

#[no_mangle]
#[allow(unsafe_code)]
pub extern "C" fn _start() -> ! {
    e::log(0xEF01); // INIT_RS_UP

    // Capture the fs control page (bootinit granted it as SharedPage#0) BEFORE we
    // mint any SharedPage of our own — otherwise find_cap_nth(SHAREDPAGE,0) would
    // later return one of init's own pages and the fs loader would map the wrong
    // frame (issue #8 follow-up: load_from_fs got None because of this race).
    // SAFETY: single-task static, written once at startup.
    unsafe {
        if let Some(slot) = e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
            FS_PAGE_SLOT = slot as i64;
            if let Some(va) = e::map_shared(slot) { VFS_PAGE = va; }
        }
    }

    // init is the root task's delegate and RESOURCE MANAGER: it mints the desktop
    // capsule objects itself (framebuffer region, input ring, notifications, and
    // device caps by scanning virtio-mmio) — no kernel pre-configuration. The only
    // things it receives from the boot chain are the manifest region + fs data page.
    let manifest_slot = e::find_cap_nth(e::CAP_REGION, 0).unwrap_or(SLOT_MANIFEST);

    // Framebuffer region (1920x1080x4), display + input notifications, input ring.
    let fb_pages: u64 = (1920u64 * 1080 * 4 + 4095) / 4096;
    let fb_slot = e::untyped_create(fb_pages)
        .and_then(|u| e::region_create_from_untyped(u, 0, fb_pages))
        .unwrap_or(SLOT_FB_REGION);
    // VMM role: mint the guest-RAM and disk regions once (scatter regions so a
    // fragmented host can still back 256 MiB / 64 MiB). grant() delegates them.
    {
        let guest_pages: u64 = 256 * 1024 * 1024 / 4096;
        if let Some(r) = e::region_create_scatter(guest_pages) {
            // SAFETY: single-task statics, set once at startup.
            unsafe { VMM_GUEST_REGION = r as isize; }
        }
        let disk_pages: u64 = 64 * 1024 * 1024 / 4096;
        if let Some(r) = e::region_create_scatter(disk_pages) {
            // SAFETY: single-task statics, set once at startup.
            unsafe { VMM_DISK_REGION = r as isize; }
        }
    }
    let disp_notif_slot = e::create_notification(0x0f | e::CAP_GRANT).unwrap_or(SLOT_DISPLAY_NOTIF);
    let input_notif_slot = e::create_notification(0x0f | e::CAP_GRANT).unwrap_or(SLOT_INPUT_NOTIF);
    let input_ring_slot = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT).unwrap_or(SLOT_INPUT_RING);
    // Device caps: scan virtio-mmio (dev id 16 = GPU, 18 = input). platform_device
    // mints a device cap into OUR table with GRANT, so grant() can pass it on.
    let mut dev_gpu_slot = SLOT_DEV_GPU;
    let mut dev_input_slot = SLOT_DEV_INPUT;
    let mut dev_net_slot = SLOT_DEV_NET;
    {
        let mut i = 0u64;
        while i < 32 {
            if let Some(dev) = e::platform_device(i) {
                if let Some(v) = e::device_map(dev) {
                    // SAFETY: volatile MMIO access to a kernel-mapped device register window.
                    let magic = unsafe { core::ptr::read_volatile(v as *const u32) };
                    if magic == 0x7472_6976 {
                        // SAFETY: volatile MMIO access to a kernel-mapped device register window.
                        let id = unsafe { core::ptr::read_volatile((v + 8) as *const u32) };
                        if id == 16 && dev_gpu_slot == SLOT_DEV_GPU { dev_gpu_slot = dev; }
                        else if id == 18 && dev_input_slot == SLOT_DEV_INPUT { dev_input_slot = dev; }
                        else if id == 1 && dev_net_slot == SLOT_DEV_NET { dev_net_slot = dev; }
                    }
                }
            }
            i += 1;
        }
    }
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    unsafe {
        CAP[1] = fb_slot; CAP[2] = input_ring_slot; CAP[3] = disp_notif_slot;
        CAP[4] = input_notif_slot; CAP[5] = dev_gpu_slot; CAP[6] = dev_input_slot;
        CAP[7] = dev_net_slot;
    }

    let base = match e::region_map(manifest_slot) {
        Some(va) => va,
        None => { e::log(0xEFB0); e::exit(1) }
    };
    // Manifest length: first word is magic; the region is zero-padded, so read the
    // declared service count from the manifest header and walk it. We pass the
    // whole mapped region (page-rounded) to the parser; it bounds by counts.
    // SAFETY: access into a kernel-provided shared page the caller owns/maps.
    let buf = e::slice_at(base, 65536);

    // Fault supervision: one notification for all services.
    let notif = match e::create_notification(0x08) {
        Some(s) => s,
        None => { e::log(0xEFB2); e::exit(1) }
    };

    let mut tids = [0usize; MAX_SVC];
    let mut persist = [false; MAX_SVC];
    let mut idx = 0usize;

    // Shared client<->compositor endpoint: create ONE and pass RECV to the
    // compositor, SEND to the client (capability-native, no global id).
    if let Some(ep) = e::create_endpoint(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT | e::CAP_SEND | e::CAP_RECV) {
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        unsafe { CLIENT_EP = ep as isize; }
    }
    // TCP-terminal endpoints: one request + one reply endpoint, shared by netstack
    // (RECV req / SEND rep) and a NETCLIENT service (SEND req / RECV rep).
    // SAFETY: single-threaded statics, set once at startup.
    unsafe {
        if let Some(e1) = e::create_endpoint(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT | e::CAP_SEND | e::CAP_RECV) { NET_REQ = e1 as isize; }
        if let Some(e2) = e::create_endpoint(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT | e::CAP_SEND | e::CAP_RECV) { NET_REP = e2 as isize; }
    }

    // Pass 1: spawn everything, granting caps per need.
    let res = parse(buf, |svc: Service| {
        if idx >= MAX_SVC {
            return;
        }
        // Resolve the image: inline ELF, or load from the VFS by path.
        let image: &[u8] = if svc.is_path {
            match load_from_fs(if svc.path.is_empty() { svc.name } else { svc.path }) {
                Some(img) => { e::log(0xEF10); img } // INIT_RS_LOADED_FROM_VFS
                None => { e::log(0xEFB4); return; }
            }
        } else {
            svc.elf
        };
        match e::spawn(image) {
            Some(t) => {
                tids[idx] = t;
                persist[idx] = svc.persist;
                let _ = e::set_supervisor(t, notif);
                grant(svc, t);
                idx += 1;
            }
            None => {
                e::log(0xEFB3);
            }
        }
    });
    if let Err(err) = res {
        // encode the specific ParseError for diagnosis
        let code = match err {
            manifest::ParseError::TooShort => 1u64,
            manifest::ParseError::BadMagic => 2,
            manifest::ParseError::BadVersion => 3,
            manifest::ParseError::TooManyServices => 4,
            manifest::ParseError::BadLength => 5,
        };
        e::log(0xEFB5 | (code << 16));
        e::exit(1);
    }
    e::log(0xEF02 | ((idx as u64) << 16)); // INIT_RS_SPAWNED n

    // Pass 2: init becomes a RESIDENT reconcile supervisor (NixOS-switch style):
    // it keeps the declared services alive and, on a RECONCILE signal on the control
    // endpoint, re-reads the manifest region and converges the running set (spawn
    // new, kill removed). The manifest region is writable by the manager; a "switch"
    // is: write the new manifest into the region, then send RECONCILE.
    e::log(0xEF03 | ((idx as u64) << 16));

    // Running set snapshot: (name_len, name[40] bytes, role, tid, persist).
    const MAXS: usize = manifest::MAX_SERVICES;
    let mut rname = [[0u8; 40]; MAXS];
    let mut rlen = [0usize; MAXS];
    let mut rrole = [0u32; MAXS];
    let mut rtid = [0usize; MAXS];
    let mut nalive = 0usize;
    // Seed from the first pass: re-parse names/roles to record them.
    let _ = parse(buf, |svc: Service| {
        if nalive >= MAXS { return; }
        let n = core::cmp::min(svc.name.len(), 40);
        for k in 0..n { rname[nalive][k] = svc.name[k]; }
        rlen[nalive] = n;
        rrole[nalive] = svc.role;
        rtid[nalive] = if nalive < idx { tids[nalive] } else { 0 };
        nalive += 1;
    });

    // Optional easyfs v3 self-test: run it here, AFTER all services are loaded
    // from the VFS and BEFORE the reconcile loop, so the single fs channel
    // (ep50/51 + shared data page) is never driven by two clients at once.
    // A product image simply omits /bin/fstest and this is a no-op.
    if let Some(ft_img) = load_from_fs(b"bin/fstest").or_else(|| load_from_fs(b"/bin/fstest")) {
        if let Some(ft) = e::spawn(ft_img) {
            if let Some(dp) = e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
                let _ = e::cap_copy(dp, ft, e::CAP_READ | e::CAP_WRITE);
            }
            if let Some(se) = e::cap_find(e::CAP_ENDPOINT, FS_REQ) {
                let _ = e::cap_copy(se as usize, ft, e::CAP_SEND);
            }
            if let Some(re) = e::cap_find(e::CAP_ENDPOINT, FS_REP) {
                let _ = e::cap_copy(re as usize, ft, e::CAP_RECV);
            }
            e::log(0xEF07); // fstest spawned by init (serialized fs owner)
            let _ = e::wait(ft); // collect it before touching the fs channel again
        }
    }

    const CTL_EP: u64 = 95;
    const RECONCILE: u64 = 1001; // re-read the manifest region and converge
    const SWITCH: u64 = 1002;    // apply a staged manifest (from the control page)
    const ROLLBACK: u64 = 1003;  // restore the previous generation, then converge

    // Generation store: init owns the generations (it owns the manifest region).
    // gen1 = the boot manifest, saved now; the control page (SharedPage#1, if
    // granted) carries a NEW manifest staged by a `switch` CLI for SWITCH.
    const GENMAX: usize = 4096;
    let mut gen1 = [0u8; GENMAX];
    let mut gen1_len = 0usize;
    let mbase0 = match e::region_map(manifest_slot) { Some(v) => v, None => 0 };
    if mbase0 != 0 {
        let l = manifest_len_at(mbase0);
        gen1_len = core::cmp::min(l, GENMAX);
        // SAFETY: access into a kernel-provided shared page the caller owns/maps.
        gen1[..gen1_len].copy_from_slice(&e::slice_at(mbase0, gen1_len));
    }
    let ctl_page = e::find_cap_nth(e::CAP_SHAREDPAGE, 1).and_then(|s| e::map_shared(s)); // staged manifest

    loop {
        let sig = e::recv(CTL_EP);
        match sig {
            RECONCILE => {
                if let Some(mb) = e::region_map(manifest_slot) {
                    // SAFETY: access into a kernel-provided shared page the caller owns/maps.
                    nalive = reconcile(e::slice_at(mb, 65536), &mut rname, &mut rlen, &mut rrole, &mut rtid, nalive, notif);
                    e::log(0xEF04 | ((nalive as u64) << 16));
                }
            }
            SWITCH => {
                // Copy the staged manifest from the control page into the live
                // manifest region, then converge.
                if let (Some(mb), Some(cp)) = (e::region_map(manifest_slot), ctl_page) {
                    let l = manifest_len_at(cp);
                    // SAFETY: access into a kernel-provided shared page the caller owns/maps.
                    e::slice_at_mut(mb, l).copy_from_slice(&e::slice_at(cp, l));
                    // SAFETY: access into a kernel-provided shared page the caller owns/maps.
                    nalive = reconcile(e::slice_at(mb, 65536), &mut rname, &mut rlen, &mut rrole, &mut rtid, nalive, notif);
                    e::log(0xEF05 | ((nalive as u64) << 16)); // switched
                }
            }
            ROLLBACK => {
                if let Some(mb) = e::region_map(manifest_slot) {
                    // SAFETY: access into a kernel-provided shared page the caller owns/maps.
                    e::slice_at_mut(mb, gen1_len).copy_from_slice(&gen1[..gen1_len]);
                    // SAFETY: access into a kernel-provided shared page the caller owns/maps.
                    nalive = reconcile(e::slice_at(mb, 65536), &mut rname, &mut rlen, &mut rrole, &mut rtid, nalive, notif);
                    e::log(0xEF06 | ((nalive as u64) << 16)); // rolled back
                }
            }
            _ => {}
        }
    }
}

/// Byte length of a manifest buffer at `base` (walks the records).
fn manifest_len_at(base: usize) -> usize {
    let p = base as *const u8;
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    let cnt = unsafe { r64m(p, 16) } as usize;
    let mut off = 24usize;
    for _ in 0..cnt {
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        let nl = unsafe { r64m(p, off) } as usize; off += 8;
        off += (nl + 7) & !7;
        // v2: path_len + path follow the name. (v1 lacked this; a v1-layout walk
        // misreads every record after the first and returns a bogus huge length.)
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        let pl = unsafe { r64m(p, off) } as usize; off += 8;
        off += (pl + 7) & !7;
        off += 16; // need + flags
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        let el = unsafe { r64m(p, off) }; off += 8;
        if el != u64::MAX { off += ((el as usize) + 7) & !7; }
    }
    off
}
#[inline]
fn r64m(p: *const u8, off: usize) -> u64 {
    // Caller passes a mapped manifest page; read 8 LE bytes.
    e::rd_u64(e::slice_at(p as usize, off + 8), off)
}


/// Converge the running set to the manifest's desired set:
///   - service in manifest but not running  -> load from VFS + spawn + grant
///   - running but no longer in manifest     -> task_kill
/// Matching is by (name, role). Returns the new number of alive services.
fn reconcile(
    mbuf: &[u8],
    rname: &mut [[u8; 40]; manifest::MAX_SERVICES],
    rlen: &mut [usize; manifest::MAX_SERVICES],
    rrole: &mut [u32; manifest::MAX_SERVICES],
    rtid: &mut [usize; manifest::MAX_SERVICES],
    mut nalive: usize,
    notif: usize,
) -> usize {
    use manifest::Service;
    // Build the desired set.
    let mut dna = [[0u8; 40]; manifest::MAX_SERVICES];   // logical NAMEs (identity)
    let mut dlen = [0usize; manifest::MAX_SERVICES];
    let mut dpath = [[0u8; 40]; manifest::MAX_SERVICES];  // fs PATHs (location)
    let mut dplen = [0usize; manifest::MAX_SERVICES];
    let mut drole = [0u32; manifest::MAX_SERVICES];
    let mut dpersist = [false; manifest::MAX_SERVICES];
    let mut dnd = 0usize;
    let _ = parse(mbuf, |svc: Service| {
        if dnd >= manifest::MAX_SERVICES { return; }
        let n = core::cmp::min(svc.name.len(), 40);
        for k in 0..n { dna[dnd][k] = svc.name[k]; }
        dlen[dnd] = n;
        // path (falls back to name for legacy manifests)
        let p = if svc.path.is_empty() { svc.name } else { svc.path };
        let pl = core::cmp::min(p.len(), 40);
        for k in 0..pl { dpath[dnd][k] = p[k]; }
        dplen[dnd] = pl;
        drole[dnd] = svc.role;
        dpersist[dnd] = svc.persist;
        dnd += 1;
    });

    // 1) Kill running services no longer desired.
    let mut i = 0usize;
    while i < nalive {
        let mut keep = false;
        for d in 0..dnd {
            if dlen[d] == rlen[i] && dna[d][..dlen[d]] == rname[i][..rlen[i]] && drole[d] == rrole[i] {
                keep = true; break;
            }
        }
        if !keep {
            let _ = e::task_kill(rtid[i]);
            // compact
            let last = nalive - 1;
            rname[i] = rname[last]; rlen[i] = rlen[last]; rrole[i] = rrole[last]; rtid[i] = rtid[last];
            nalive -= 1;
            continue; // re-check index i (now old last)
        }
        i += 1;
    }

    // 2) Spawn desired services not yet running.
    for d in 0..dnd {
        let mut running = false;
        for a in 0..nalive {
            if rlen[a] == dlen[d] && rname[a][..rlen[a]] == dna[d][..dlen[d]] && rrole[a] == drole[d] {
                running = true; break;
            }
        }
        if running || nalive >= manifest::MAX_SERVICES {
            continue;
        }
        let path = &dpath[d][..dplen[d]];
        if let Some(img) = load_from_fs(path) {
            if let Some(t) = e::spawn(img) {
                let _ = e::set_supervisor(t, notif);
                // role-based grant needs a Service view; reconstruct minimal grant
                grant_role(drole[d], t);
                rname[nalive] = dna[d];
                rlen[nalive] = dlen[d];
                rrole[nalive] = drole[d];
                rtid[nalive] = t;
                nalive += 1;
            }
        }
    }
    let _ = dpersist;
    nalive
}

/// Grant capabilities for a service by role (same layout as grant()).
fn grant_role(role: u32, target: usize) {
    use manifest::role;
    match role {
        role::GPU => {
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[5] }, target, e::CAP_READ | e::CAP_WRITE);
            if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                let _ = e::cap_copy(q, target, e::CAP_READ | e::CAP_WRITE);
            }
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[1] }, target, e::CAP_READ | e::CAP_WRITE);
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[3] }, target, e::CAP_RECV);
        }
        role::COMPOSITOR => {
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[1] }, target, e::CAP_READ | e::CAP_WRITE);
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[2] }, target, e::CAP_READ | e::CAP_WRITE);
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[4] }, target, e::CAP_RECV);
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[3] }, target, e::CAP_SEND);
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let ep = unsafe { CLIENT_EP };
            if ep >= 0 { let _ = e::cap_copy(ep as usize, target, e::CAP_RECV); }
        }
        role::CLIENT => {
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let ep = unsafe { CLIENT_EP };
            if ep >= 0 { let _ = e::cap_copy(ep as usize, target, e::CAP_SEND); }
        }
        role::VMM => {
            // Guest RAM (region#0) + disk (region#1), then the fs channel so the
            // VMM can self-load /guest/* from the rootfs (route-B). #13.
            // SAFETY: single-task statics read here; caps carry GRANT.
            let g = unsafe { VMM_GUEST_REGION };
            if g >= 0 { let _ = e::cap_copy(g as usize, target, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT); }
            let d = unsafe { VMM_DISK_REGION };
            if d >= 0 { let _ = e::cap_copy(d as usize, target, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT); }
            let fs_slot = unsafe { FS_PAGE_SLOT };
            if fs_slot >= 0 { let _ = e::cap_copy(fs_slot as usize, target, e::CAP_READ | e::CAP_WRITE); }
            if let Some(se) = e::cap_find(e::CAP_ENDPOINT, FS_REQ) {
                let _ = e::cap_copy(se as usize, target, e::CAP_SEND | e::CAP_GRANT);
            }
            if let Some(re) = e::cap_find(e::CAP_ENDPOINT, FS_REP) {
                let _ = e::cap_copy(re as usize, target, e::CAP_RECV | e::CAP_GRANT);
            }
            return;
        }
        role::NET => {
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[7] }, target, e::CAP_READ | e::CAP_WRITE);
            for _ in 0..4 {
                if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                    let _ = e::cap_copy(q, target, e::CAP_READ | e::CAP_WRITE);
                }
            }
            // TCP-terminal endpoints: netstack receives requests, sends replies.
            unsafe {
                if NET_REQ >= 0 { let _ = e::cap_copy(NET_REQ as usize, target, e::CAP_RECV); }
                if NET_REP >= 0 { let _ = e::cap_copy(NET_REP as usize, target, e::CAP_SEND); }
            }
        }
        _ => {}
    }
}


/// Load a service image from the VFS server by path. Uses the shared page init
/// allocates at startup (`VFS_PAGE`) and the fs endpoints ep50(send)/ep51(recv).
/// Returns a slice over the loaded bytes (in VFS_PAGE) or None.
///
/// Protocol (see easyfs_rs): PATH_OPEN(-10) path at page[0] -> reply (len<<16|tok);
/// READ_CHUNK(-11) tok@page[256], chunk@page[264] -> reply n, data at page[2048].
fn load_from_fs(path: &[u8]) -> Option<&'static [u8]> {
    // Dataspace model (seL4/Genode): one control IPC to get the size, then the fs
    // server decodes the WHOLE file straight into a shared buffer we pass it — no
    // per-chunk READ_CHUNK loop, no 1 MiB cap, no offset constants to drift.
    // Use the fs control page captured at startup (NOT find_cap_nth here — init's
    // own SharedPages would shadow SharedPage#0).
    // SAFETY: single-task static, set once at startup.
    let slot = { let s = unsafe { FS_PAGE_SLOT }; if s < 0 { return None; } s as usize };
    let mut ctl = e::SharedPage::map(slot, 4096)?;
    let (buf, len) = e::fs_read_all(FS_REQ, FS_REP, &mut ctl, path)?;
    // Keep the buffer alive for the process lifetime (services are spawned from it,
    // and the returned slice aliases it). The buffer's frames stay mapped.
    let base = buf.base();
    core::mem::forget(buf);
    Some(e::slice_at(base, len))
}

#[inline]
fn wr64p(p: *mut u8, off: usize, v: u64) {
    // Caller passes a mapped page; write 8 LE bytes.
    e::wr_u64(e::slice_at_mut(p as usize, off + 8), off, v);
}

/// Grant a service the capabilities its `need` mask requests, using the capsule
/// slots the kernel provided to init.
fn grant(svc: Service, target: usize) {
    use manifest::role;
    // Role-driven capability wiring: each well-known subsystem expects an exact
    // cap layout (by kind+order). Init mints the shared resources once and hands
    // each service its slice per its declared role. Generic PAGE/CLOCK needs are
    // still honoured for role-less services.
    let n = svc.need;
    match svc.role {
        role::GPU => {
            // device, queue page (sp#0), fb (region#0), display notif (notif#0 RECV).
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[5] }, target, e::CAP_READ | e::CAP_WRITE); // device
            if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                let _ = e::cap_copy(q, target, e::CAP_READ | e::CAP_WRITE);
            }
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[1] }, target, e::CAP_READ | e::CAP_WRITE); // fb
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[3] }, target, e::CAP_RECV);                // disp notif
            return;
        }
        role::INPUT => {
            // device, qpage/evpage/cfg (sp#0,1,2), ring (sp#3), irq notif (notif#0 RECV),
            // input notif (notif#1 SEND).
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[6] }, target, e::CAP_READ | e::CAP_WRITE); // device
            // qpage, evpage: full RW; cfg: set persistent=1 (offset 8) and this
            // device's input-ring slot index (offset 16) so the driver runs resident.
            if let Some(p) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                let _ = e::cap_copy(p, target, e::CAP_READ | e::CAP_WRITE); // sp#0 qpage
            }
            if let Some(p) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                let _ = e::cap_copy(p, target, e::CAP_READ | e::CAP_WRITE); // sp#1 evpage
            }
            if let Some(cfg) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                if let Some(cv) = e::map_shared(cfg) {
                    let f = e::slice_at_mut(cv, 32);
                    // cfg[8] = 1 (persistent), cfg[16] = slot index (keyboard => 0).
                    for k in 0..8 { f[8 + k] = 0; }
                    f[8] = 1;
                    for k in 0..8 { f[16 + k] = 0; }
                }
                let _ = e::cap_copy(cfg, target, e::CAP_READ); // sp#2 cfg
            }
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[2] }, target, e::CAP_READ | e::CAP_WRITE); // ring
            if let Some(irq) = e::create_notification(0x0f | e::CAP_GRANT) {
                let _ = e::cap_copy(irq, target, e::CAP_RECV);
            }
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[4] }, target, e::CAP_SEND);                // input notif
            return;
        }
        role::COMPOSITOR => {
            // fb (region#0), ring (sp#0), input notif (notif#0 RECV),
            // display notif (notif#1 SEND), client endpoint (RECV).
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[1] }, target, e::CAP_READ | e::CAP_WRITE); // fb
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[2] }, target, e::CAP_READ | e::CAP_WRITE); // ring
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[4] }, target, e::CAP_RECV);                // input notif
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[3] }, target, e::CAP_SEND);                // disp notif
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let ep = unsafe { CLIENT_EP };
            if ep >= 0 { let _ = e::cap_copy(ep as usize, target, e::CAP_RECV); }
            return;
        }
        role::CLIENT => {
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let ep = unsafe { CLIENT_EP };
            if ep >= 0 { let _ = e::cap_copy(ep as usize, target, e::CAP_SEND); }
            return;
        }
        role::NETCLIENT => {
            // SAFETY: single-threaded statics; client SEND req / RECV rep.
            unsafe {
                if NET_REQ >= 0 { let _ = e::cap_copy(NET_REQ as usize, target, e::CAP_SEND); }
                if NET_REP >= 0 { let _ = e::cap_copy(NET_REP as usize, target, e::CAP_RECV); }
            }
            return;
        }
        role::FETCH => {
            // Network-to-disk fetcher: net terminal + writable fs, in one task.
            // Order matters for the client's find_endpoint_nth: grant the NET
            // endpoints (0,1) first, then the FS endpoints (2,3).
            // SAFETY: single-threaded statics; net SEND req / RECV rep.
            unsafe {
                if NET_REQ >= 0 { let _ = e::cap_copy(NET_REQ as usize, target, e::CAP_SEND); }
                if NET_REP >= 0 { let _ = e::cap_copy(NET_REP as usize, target, e::CAP_RECV); }
            }
            // FS control page (init captured bootinit's SharedPage#0) + endpoints.
            let fs_slot = unsafe { FS_PAGE_SLOT };
            if fs_slot >= 0 { let _ = e::cap_copy(fs_slot as usize, target, e::CAP_READ | e::CAP_WRITE); }
            if let Some(se) = e::cap_find(e::CAP_ENDPOINT, FS_REQ) {
                let _ = e::cap_copy(se as usize, target, e::CAP_SEND);
            }
            if let Some(re) = e::cap_find(e::CAP_ENDPOINT, FS_REP) {
                let _ = e::cap_copy(re as usize, target, e::CAP_RECV);
            }
            return;
        }
        role::VMM => {
            // Guest RAM (region#0) + disk (region#1), then the fs channel so the
            // VMM can self-load /guest/* from the rootfs (route-B). #13.
            // SAFETY: single-task statics read here; caps carry GRANT.
            let g = unsafe { VMM_GUEST_REGION };
            if g >= 0 { let _ = e::cap_copy(g as usize, target, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT); }
            let d = unsafe { VMM_DISK_REGION };
            if d >= 0 { let _ = e::cap_copy(d as usize, target, e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT); }
            let fs_slot = unsafe { FS_PAGE_SLOT };
            if fs_slot >= 0 { let _ = e::cap_copy(fs_slot as usize, target, e::CAP_READ | e::CAP_WRITE); }
            if let Some(se) = e::cap_find(e::CAP_ENDPOINT, FS_REQ) {
                let _ = e::cap_copy(se as usize, target, e::CAP_SEND | e::CAP_GRANT);
            }
            if let Some(re) = e::cap_find(e::CAP_ENDPOINT, FS_REP) {
                let _ = e::cap_copy(re as usize, target, e::CAP_RECV | e::CAP_GRANT);
            }
            return;
        }
        role::NET => {
            // device (net), then 4 DMA shared pages minted here so the driver sees
            // SharedPage#0=rxq, #1=txq, #2=rxbuf, #3=data (by kind+order).
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let _ = e::cap_copy(unsafe { CAP[7] }, target, e::CAP_READ | e::CAP_WRITE);
            for _ in 0..4 {
                if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                    let _ = e::cap_copy(q, target, e::CAP_READ | e::CAP_WRITE);
                }
            }
            // SAFETY: single-threaded statics; netstack RECV req / SEND rep.
            unsafe {
                if NET_REQ >= 0 { let _ = e::cap_copy(NET_REQ as usize, target, e::CAP_RECV); }
                if NET_REP >= 0 { let _ = e::cap_copy(NET_REP as usize, target, e::CAP_SEND); }
            }
            return;
        }
        _ => {}
    }
    // Generic (role-less) needs.
    if n.has(CapNeed::PAGE) {
        if let Some(slot) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
            let _ = e::cap_copy(slot, target, e::CAP_READ | e::CAP_WRITE);
        }
    }
    if n.has(CapNeed::CLOCK) {
        let _ = e::cap_copy(SLOT_CLOCK, target, e::CAP_READ);
    }
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    if n.has(CapNeed::FRAMEBUFFER) { let _ = e::cap_copy(unsafe { CAP[1] }, target, e::CAP_READ | e::CAP_WRITE); }
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    if n.has(CapNeed::INPUT_EVENT) { let _ = e::cap_copy(unsafe { CAP[2] }, target, e::CAP_READ | e::CAP_WRITE); }
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    if n.has(CapNeed::DISPLAY_NOTIF) { let _ = e::cap_copy(unsafe { CAP[3] }, target, e::CAP_SEND); }
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    if n.has(CapNeed::INPUT_NOTIF) { let _ = e::cap_copy(unsafe { CAP[4] }, target, e::CAP_RECV); }
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    if n.has(CapNeed::DEVICE_GPU) { let _ = e::cap_copy(unsafe { CAP[5] }, target, e::CAP_READ | e::CAP_WRITE); }
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    if n.has(CapNeed::DEVICE_INPUT) { let _ = e::cap_copy(unsafe { CAP[6] }, target, e::CAP_READ | e::CAP_WRITE); }
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    if n.has(CapNeed::DEVICE_NET) { let _ = e::cap_copy(unsafe { CAP[7] }, target, e::CAP_READ | e::CAP_WRITE); }
}
