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
// Discovered capsule slots (filled in _start, read by grant()).
static mut CAP: [usize; 7] = [0, 2, 3, 4, 5, 6, 7]; // clock, fb, ring, disp, inpnotif, gpu, input

const MAX_SVC: usize = manifest::MAX_SERVICES;

/// VFS loader state: a shared page used as the fs protocol buffer + the loaded
/// image; and the fs endpoints init must borrow. Set in `_start` before parsing.
static mut VFS_PAGE: usize = 0;
/// Cap slot of the shared client<->compositor endpoint (created once, passed to both).
static mut CLIENT_EP: usize = 0;
const FS_REQ: u64 = 50;
const FS_REP: u64 = 51;

#[no_mangle]
#[allow(unsafe_code)]
pub extern "C" fn _start() -> ! {
    e::log(0xEF01); // INIT_RS_UP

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
    let disp_notif_slot = e::create_notification(0x0f | e::CAP_GRANT).unwrap_or(SLOT_DISPLAY_NOTIF);
    let input_notif_slot = e::create_notification(0x0f | e::CAP_GRANT).unwrap_or(SLOT_INPUT_NOTIF);
    let input_ring_slot = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT).unwrap_or(SLOT_INPUT_RING);
    // Device caps: scan virtio-mmio (dev id 16 = GPU, 18 = input). platform_device
    // mints a device cap into OUR table with GRANT, so grant() can pass it on.
    let mut dev_gpu_slot = SLOT_DEV_GPU;
    let mut dev_input_slot = SLOT_DEV_INPUT;
    {
        let mut i = 0u64;
        while i < 32 {
            if let Some(dev) = e::platform_device(i) {
                if let Some(v) = e::device_map(dev) {
                    let magic = unsafe { core::ptr::read_volatile(v as *const u32) };
                    if magic == 0x7472_6976 {
                        let id = unsafe { core::ptr::read_volatile((v + 8) as *const u32) };
                        if id == 16 && dev_gpu_slot == SLOT_DEV_GPU { dev_gpu_slot = dev; }
                        else if id == 18 && dev_input_slot == SLOT_DEV_INPUT { dev_input_slot = dev; }
                    }
                }
            }
            i += 1;
        }
    }
    unsafe {
        CAP[1] = fb_slot; CAP[2] = input_ring_slot; CAP[3] = disp_notif_slot;
        CAP[4] = input_notif_slot; CAP[5] = dev_gpu_slot; CAP[6] = dev_input_slot;
    }

    let base = match e::region_map(manifest_slot) {
        Some(va) => va,
        None => { e::log(0xEFB0); e::exit(1) }
    };
    // Manifest length: first word is magic; the region is zero-padded, so read the
    // declared service count from the manifest header and walk it. We pass the
    // whole mapped region (page-rounded) to the parser; it bounds by counts.
    let buf = unsafe { core::slice::from_raw_parts(base as *const u8, 65536) };

    // Fault supervision: one notification for all services.
    let notif = match e::create_notification(0x08) {
        Some(s) => s,
        None => { e::log(0xEFB2); e::exit(1) }
    };

    let mut tids = [0usize; MAX_SVC];
    let mut persist = [false; MAX_SVC];
    let mut idx = 0usize;

    // VFS loader buffer: init must share the SAME data page as the fs server (the
    // fs writes chunk data into its page; init reads it back from the same page).
    // The kernel grants init that SharedPage when a path-based boot is used. If
    // there is no such page (no path services), the loader is simply unused.
    if let Some(slot) = e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
        if let Some(va) = e::map_shared(slot) {
            unsafe { VFS_PAGE = va; }
        }
    }

    // Shared client<->compositor endpoint: create ONE and pass RECV to the
    // compositor, SEND to the client (capability-native, no global id).
    if let Some(ep) = e::create_endpoint(0x0f | e::CAP_GRANT) {
        unsafe { CLIENT_EP = ep; }
    }

    // Pass 1: spawn everything, granting caps per need.
    let res = parse(buf, |svc: Service| {
        if idx >= MAX_SVC {
            return;
        }
        // Resolve the image: inline ELF, or load from the VFS by path.
        let image: &[u8] = if svc.is_path {
            match load_from_fs(svc.name) {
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

    // Pass 2: reap non-persistent services; leave persistent ones running (the
    // desktop stays resident). If there are persistent services, init's job is to
    // keep supervising them — but a boot test cannot block forever, so we report
    // and exit once the non-persistent tasks are reaped.
    let mut done = 0u64;
    let mut resident = 0u64;
    for i in 0..idx {
        if persist[i] {
            resident += 1;
        } else {
            let _ = e::wait(tids[i]);
            done += 1;
        }
    }
    // Report: how many were reaped vs left resident.
    e::log(0xEF03 | (done << 16) | (resident << 32));
    e::exit(0)
}

/// Load a service image from the VFS server by path. Uses the shared page init
/// allocates at startup (`VFS_PAGE`) and the fs endpoints ep50(send)/ep51(recv).
/// Returns a slice over the loaded bytes (in VFS_PAGE) or None.
///
/// Protocol (see easyfs_rs): PATH_OPEN(-10) path at page[0] -> reply (len<<16|tok);
/// READ_CHUNK(-11) tok@page[256], chunk@page[264] -> reply n, data at page[2048].
fn load_from_fs(path: &[u8]) -> Option<&'static [u8]> {
    let base = unsafe { VFS_PAGE };
    if base == 0 {
        return None;
    }
    let pg = base as *mut u8;
    // Write path (NUL-terminated) at page[1024]; the fs/blk only touch [0..512]
    // (superblock temp) and [2048..] (chunk data), so this region is stable.
    const P_PATH: usize = 1024;
    let n = core::cmp::min(path.len(), 255);
    for i in 0..n {
        unsafe { *pg.add(P_PATH + i) = path[i]; }
    }
    unsafe { *pg.add(P_PATH + n) = 0; }
    // PATH_OPEN (-10): reply = (len<<16) | token.
    e::send(FS_REQ, 0u64.wrapping_sub(10));
    let rep = e::recv(FS_REP);
    if rep == 0 {
        return None;
    }
    let len = (rep >> 16) as usize;
    let tok = rep & 0xffff;
    if len == 0 || len > 1024 * 1024 {
        return None;
    }
    // Destination for the assembled image. Small files fit after the protocol
    // region of the shared page; larger ones get their own sized region (services
    // like the compositor are tens of KB and must be loadable in full).
    const ELF_BASE: usize = 1536; // within the fs page, disjoint from protocol areas
    let dest_base: usize = if len <= 4096 - ELF_BASE {
        (base + ELF_BASE) as usize
    } else {
        let pages = ((len + 4095) / 4096) as u64;
        match e::untyped_create(pages).and_then(|u| e::region_create_from_untyped(u, 0, pages)).and_then(|r| e::region_map(r)) {
            Some(v) => v as usize,
            None => return None,
        }
    };
    // READ_CHUNK (-11): fs stages each 512B chunk at pg[512..]; copy into dest.
    let mut off = 0usize;
    let mut chunk = 0usize;
    while off < len {
        wr64p(pg, 1280, tok);
        wr64p(pg, 1288, chunk as u64);
        e::send(FS_REQ, 0u64.wrapping_sub(11));
        let got = e::recv(FS_REP) as usize;
        if got == 0 {
            break;
        }
        let cnt = core::cmp::min(got, len - off);
        for k in 0..cnt {
            let src = unsafe { *pg.add(512 + k) };
            unsafe { *(dest_base as *mut u8).add(off + k) = src; }
        }
        off += cnt;
        chunk += 1;
    }
    if off != len {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(dest_base as *const u8, len) })
}

#[inline]
fn wr64p(p: *mut u8, off: usize, v: u64) {
    let mut x = v;
    for i in 0..8usize {
        unsafe { *p.add(off + i) = (x & 0xff) as u8; }
        x >>= 8;
    }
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
            let _ = e::cap_copy(unsafe { CAP[5] }, target, e::CAP_READ | e::CAP_WRITE); // device
            if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                let _ = e::cap_copy(q, target, e::CAP_READ | e::CAP_WRITE);
            }
            let _ = e::cap_copy(unsafe { CAP[1] }, target, e::CAP_READ | e::CAP_WRITE); // fb
            let _ = e::cap_copy(unsafe { CAP[3] }, target, e::CAP_RECV);                // disp notif
            return;
        }
        role::INPUT => {
            // device, qpage/evpage/cfg (sp#0,1,2), ring (sp#3), irq notif (notif#0 RECV),
            // input notif (notif#1 SEND).
            let _ = e::cap_copy(unsafe { CAP[6] }, target, e::CAP_READ | e::CAP_WRITE); // device
            for _ in 0..3 {
                if let Some(p) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                    let _ = e::cap_copy(p, target, e::CAP_READ | e::CAP_WRITE);
                }
            }
            let _ = e::cap_copy(unsafe { CAP[2] }, target, e::CAP_READ | e::CAP_WRITE); // ring
            if let Some(irq) = e::create_notification(0x0f | e::CAP_GRANT) {
                let _ = e::cap_copy(irq, target, e::CAP_RECV);
            }
            let _ = e::cap_copy(unsafe { CAP[4] }, target, e::CAP_SEND);                // input notif
            return;
        }
        role::COMPOSITOR => {
            // fb (region#0), ring (sp#0), input notif (notif#0 RECV),
            // display notif (notif#1 SEND), client endpoint (RECV).
            let _ = e::cap_copy(unsafe { CAP[1] }, target, e::CAP_READ | e::CAP_WRITE); // fb
            let _ = e::cap_copy(unsafe { CAP[2] }, target, e::CAP_READ | e::CAP_WRITE); // ring
            let _ = e::cap_copy(unsafe { CAP[4] }, target, e::CAP_RECV);                // input notif
            let _ = e::cap_copy(unsafe { CAP[3] }, target, e::CAP_SEND);                // disp notif
            let ep = unsafe { CLIENT_EP };
            if ep != 0 { let _ = e::cap_copy(ep, target, e::CAP_RECV); }
            return;
        }
        role::CLIENT => {
            let ep = unsafe { CLIENT_EP };
            if ep != 0 { let _ = e::cap_copy(ep, target, e::CAP_SEND); }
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
    if n.has(CapNeed::FRAMEBUFFER) { let _ = e::cap_copy(unsafe { CAP[1] }, target, e::CAP_READ | e::CAP_WRITE); }
    if n.has(CapNeed::INPUT_EVENT) { let _ = e::cap_copy(unsafe { CAP[2] }, target, e::CAP_READ | e::CAP_WRITE); }
    if n.has(CapNeed::DISPLAY_NOTIF) { let _ = e::cap_copy(unsafe { CAP[3] }, target, e::CAP_SEND); }
    if n.has(CapNeed::INPUT_NOTIF) { let _ = e::cap_copy(unsafe { CAP[4] }, target, e::CAP_RECV); }
    if n.has(CapNeed::DEVICE_GPU) { let _ = e::cap_copy(unsafe { CAP[5] }, target, e::CAP_READ | e::CAP_WRITE); }
    if n.has(CapNeed::DEVICE_INPUT) { let _ = e::cap_copy(unsafe { CAP[6] }, target, e::CAP_READ | e::CAP_WRITE); }
}
