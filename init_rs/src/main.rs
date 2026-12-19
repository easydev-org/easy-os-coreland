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

use easyrt as e;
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
static mut CAP: [usize; 9] = [0, 2, 3, 4, 5, 6, 7, 8, 0]; // clock, fb, ring, disp, inpnotif, gpu, input, net, blk-data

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
static mut NET_OPEN: isize = -1;   // per-zone TCP session OPEN endpoint (netstack RECV)
static mut NET_POLICY: isize = -1; // per-zone ACL policy endpoint (netstack RECV)
// VMM role resources (created once at init startup, delegated in grant()):
// region#0 = guest RAM (256 MiB, scatter-friendly), region#1 = disk (64 MiB).
/// Guest RAM / disk sizes the init mints for a VMM (MiB). Guest RAM is a scatter
/// region, so this can be large (bounded by host RAM, not by contiguity). The VMM
/// derives its EPT size from the actual region (`region_pages`), so this value is
/// a policy default, not a hard capability.
const GUEST_RAM_MIB: u32 = 1024; // 1 GiB default
const DISK_RAM_MIB: u32 = 64;    // 64 MiB disk
static mut VMM_GUEST_REGION: isize = -1;
static mut VMM_DISK_REGION: isize = -1;
// Endpoints by cap order (no numeric ids). bootinit grants init, in order:
//   EP#0=fs_req, EP#1=fs_rep, EP#2=ctl.
use core::sync::atomic::AtomicU64;
static mut CTL_EP_ID: u64 = 0;
static FS_OPEN_EP: AtomicU64 = AtomicU64::new(0);
#[inline] fn fs_open_ep() -> u64 { FS_OPEN_EP.load(core::sync::atomic::Ordering::Relaxed) }
// init opens ONE fs session at startup and reuses it to load service images.
static mut FS_SESSION: Option<e::FsSession> = None;

#[allow(unsafe_code)]
fn main() -> ! {
    e::log(0xEF01);
    // Resolve fs + ctl endpoints from capability order (no numeric ids).
    {
        use core::sync::atomic::Ordering;
        FS_OPEN_EP.store(match e::endpoint_named(manifest::endpoint::INIT_FS_REQ){Some(x)=>x,None=>{e::log(0xEFE0);e::exit(1);}}, Ordering::Relaxed);
        unsafe { CTL_EP_ID = match e::endpoint_named(manifest::endpoint::INIT_CTL){Some(x)=>x,None=>0}; }
    } // INIT_RS_UP

    // Capture the fs control page (bootinit granted it as SharedPage#0) BEFORE we
    // mint any SharedPage of our own — otherwise find_cap_nth(SHAREDPAGE,0) would
    // later return one of init's own pages and the fs loader would map the wrong
    // frame (issue #8 follow-up: load_from_fs got None because of this race).
    // SAFETY: single-task static, written once at startup.
    unsafe {
        // blk-data is now a 256 KiB SharedRegion (fallback: 1-page SharedPage).
        if let Some(slot) = e::cap_slot_named(e::CAP_REGION, b"blk-data") {
            FS_PAGE_SLOT = slot as i64;
            if let Some(va) = e::region_map(slot) { VFS_PAGE = va; }
        } else if let Some(slot) = e::cap_slot_named(e::CAP_SHAREDPAGE, b"blk-data") {
            FS_PAGE_SLOT = slot as i64;
            if let Some(va) = e::map_shared(slot) { VFS_PAGE = va; }
        }
    }

    // init is the root task's delegate and RESOURCE MANAGER: it mints the desktop
    // capsule objects itself (framebuffer region, input ring, notifications, and
    // device caps by scanning virtio-mmio) — no kernel pre-configuration. The only
    // things it receives from the boot chain are the manifest region + fs data page.
    let manifest_slot = e::cap_slot_named(e::CAP_REGION, b"manifest-region").unwrap_or(SLOT_MANIFEST);

    // Framebuffer region (1920x1080x4), display + input notifications, input ring.
    let fb_pages: u64 = (1920u64 * 1080 * 4 + 4095) / 4096;
    let fb_slot = e::untyped_create(fb_pages)
        .and_then(|u| e::region_create_from_untyped(u, 0, fb_pages))
        .unwrap_or(SLOT_FB_REGION);
    // VMM role: mint the guest-RAM and disk regions once. Scatter regions back
    // them with INDIVIDUAL frames, so a guest RAM far larger than any single
    // contiguous run (and far past the old 256 MiB) is fine — the kernel PMM now
    // manages all host RAM. The size is one named constant so it scales with the
    // host; the VMM sizes its EPT to the ACTUAL region (region_pages), not this
    // number, so mismatches are harmless.
    {
        let guest_pages: u64 = (GUEST_RAM_MIB as u64) * 1024 * 1024 / 4096;
        if let Some(r) = e::region_create_scatter(guest_pages) {
            // SAFETY: single-task statics, set once at startup.
            unsafe { VMM_GUEST_REGION = r as isize; }
        }
        let disk_pages: u64 = (DISK_RAM_MIB as u64) * 1024 * 1024 / 4096;
        if let Some(r) = e::region_create_scatter(disk_pages) {
            // SAFETY: single-task statics, set once at startup.
            unsafe { VMM_DISK_REGION = r as isize; }
        }
    }
    let disp_notif_slot = e::create_notification(0x0f | e::CAP_GRANT).unwrap_or(SLOT_DISPLAY_NOTIF);
    let input_notif_slot = e::create_notification(0x0f | e::CAP_GRANT).unwrap_or(SLOT_INPUT_NOTIF);
    let input_ring_slot = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT).unwrap_or(SLOT_INPUT_RING);
    // The block-DMA page shared between the block driver (hostblk/virtio_blk) and
    // the filesystem server. init mints it once; both request BLK_DATA_RW so they
    // map the SAME frame (zero-copy sector transfers).
    let blk_data_slot = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT).unwrap_or(0);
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
        CAP[7] = dev_net_slot; CAP[8] = blk_data_slot;
    }

    let base = match e::region_map(manifest_slot) {
        Some(va) => va,
        None => { e::log(0xEFB0); e::exit(1) }
    };
    // Manifest length: first word is magic; the region is zero-padded, so read the
    // declared service count from the manifest header and walk it. We pass the
    // whole mapped region (page-rounded) to the parser; it bounds by counts.
    // SAFETY: access into a kernel-provided shared page the caller owns/maps.
    // Size the manifest buffer to the WHOLE region (page-rounded), not a fixed
    // 64 KiB: inline-ELF manifests (initramfs-style, no fs) can exceed that. Fall
    // back to 64 KiB if the region size is unknown.
    let mlen = { let pg = e::region_pages(manifest_slot); if pg > 0 { pg * 4096 } else { 65536 } };
    // SAFETY: access into a kernel-provided shared page the caller owns/maps.
    let buf = e::slice_at(base, mlen);

    // Fault supervision (seL4 fault endpoint): one Endpoint for all services.
    // A fault in a supervised task is delivered there as a one-shot IPC Call
    // whose message badge is the faulting task's tid; init kills the faulted
    // task and reconcile respawns it.
    let notif = match e::create_endpoint(e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
        Some(s) => s,
        None => { e::log(0xEFB2); e::exit(1) }
    };
    let fault_ep_id = e::cap_objid(notif).unwrap_or(0);

    // v3 zones section: each zone names its manager service and the VFS path of
    // its own manifest fragment. init copies the fragment into a private
    // SharedRegion and hands it ONLY to that zone's manager (named "zone-cfg").
    let mut znames = [[0u8; 32]; MAX_SVC];
    let mut zlens = [0usize; MAX_SVC];
    let mut zcfgs = [[0u8; 40]; MAX_SVC];
    let mut zclens = [0usize; MAX_SVC];
    let mut zmgrs = [[0u8; 32]; MAX_SVC];
    let mut zmlens = [0usize; MAX_SVC];
    let mut nzones = 0usize;
    {
        let _ = manifest::parse_zones(buf, |z: manifest::Zone| {
            if nzones >= MAX_SVC { return; }
            let n = core::cmp::min(z.name.len(), 32);
            znames[nzones][..n].copy_from_slice(&z.name[..n]); zlens[nzones] = n;
            let c = core::cmp::min(z.cfg_path.len(), 40);
            zcfgs[nzones][..c].copy_from_slice(&z.cfg_path[..c]); zclens[nzones] = c;
            let m = core::cmp::min(z.manager.len(), 32);
            zmgrs[nzones][..m].copy_from_slice(&z.manager[..m]); zmlens[nzones] = m;
            nzones += 1;
        });
        if nzones > 0 { e::log(0xEF60 | ((nzones as u64) << 16)); }
    }

    let mut tids = [0usize; MAX_SVC];
    let mut persist = [false; MAX_SVC];
    let mut snames = [[0u8; 32]; MAX_SVC]; // logical name per tid slot (for name routing)
    let mut slens = [0usize; MAX_SVC];
    let mut szones = [[0u8; 32]; MAX_SVC]; // zone name per tid slot (empty = root)
    let mut szlens = [0usize; MAX_SVC];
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
        // Per-zone network session endpoints: the session OPEN endpoint (netstack
        // RECV side = same rendezvous as NET_REQ? No: separate so a session is
        // distinguishable from the legacy shared terminal) and the ACL policy
        // endpoint. Init mints them; netstack gets RECV, zone managers SEND.
        if let Some(e3) = e::create_endpoint(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT | e::CAP_SEND | e::CAP_RECV) { NET_OPEN = e3 as isize; }
        if let Some(e4) = e::create_endpoint(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT | e::CAP_SEND | e::CAP_RECV) { NET_POLICY = e4 as isize; }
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
        match e::spawn_suspended(image) {
            Some(t) => {
                tids[idx] = t;
                persist[idx] = svc.persist;
                // Record the logical name + zone for later name-based routing.
                let nl = core::cmp::min(svc.name.len(), 32);
                snames[idx][..nl].copy_from_slice(&svc.name[..nl]);
                slens[idx] = nl;
                let zl = core::cmp::min(svc.zone.len(), 32);
                szones[idx][..zl].copy_from_slice(&svc.zone[..zl]);
                szlens[idx] = zl;
                let _ = e::set_fault_endpoint(t, Some(notif));
                grant(svc, t);
                // Zone manager: copy its zone's manifest fragment from the VFS into
                // a private SharedRegion cap named "zone-cfg" and grant it here.
                let mut wants_zcfg = false;
                for k in 0..svc.ifaces.len() {
                    if let Some(it) = svc.ifaces.get(k) {
                        if it.ty == manifest::iface::ZONE_CFG_REGION { wants_zcfg = true; }
                    }
                }
                if wants_zcfg {
                    let mut zi = 0usize;
                    while zi < nzones {
                        let ml = zmlens[zi];
                        if ml == svc.name.len() && &zmgrs[zi][..ml] == svc.name {
                            let cl = zclens[zi];
                            if let Some(img) = load_from_fs(&zcfgs[zi][..cl]) {
                                let pages = ((img.len() + 24 + 4095) / 4096) as u64;
                                if let Some(rgn) = e::region_create_scatter(pages) {
                                    if let Some(va) = e::region_map(rgn) {
                                        // Header: [u64 zone_name_len][zone pad8][u64 frag_len][fragment pad8]
                                        let zn = zlens[zi];
                                        let hdr = 8 + ((zn + 7) & !7);
                                        wr64p(va as *mut u8, 0, zn as u64);
                                        let dst = (va + 8) as *mut u8;
                                        for k in 0..zn { unsafe { *dst.add(k) = znames[zi][k]; } }
                                        wr64p((va + hdr) as *mut u8, 0, img.len() as u64);
                                        let fsrc = (va + hdr + 8) as *mut u8;
                                        for k in 0..img.len() { unsafe { *fsrc.add(k) = img[k]; } }
                                        let _ = e::cap_mint_at(rgn, t, e::named_slot(b"zone-cfg"), e::CAP_READ | e::CAP_WRITE, 0);
                                        e::log(0xEF61 | ((zi as u64) << 16));
                                    }
                                }
                            } else {
                                e::log(0xEF62);
                            }
                            break;
                        }
                        zi += 1;
                    }
                }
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
            manifest::ParseError::UnknownIface => 6,
        };
        e::log(0xEFB5 | (code << 16));
        e::exit(1);
    }
    e::log(0xEF02 | ((idx as u64) << 16)); // INIT_RS_SPAWNED n

    // ---- Pass 1b: NAMED service-session routing (v0.1, B-class) ----------
    // This is the Genode <provides>/<route> model. init NEVER interprets the
    // protocol between two services — it only mints a session endpoint pair for each
    // provided name and hands the endpoints around by NAME. Two components written
    // by different people at different times interconnect purely by the shared name.
    //
    // Provide side: for each `provides` name of service S, mint an Endpoint (S holds
    // RECV; it is the session server), and record name -> (ep_objid). Then grant S
    // the endpoint as its "provided session" capability (RECV|GRANT).
    // Want side: for each `wants` name of service C, find the provider's endpoint and
    // grant C a SEND cap to it (in wants order) so C can call it.
    route_provides_wants(buf, &tids, &snames, &slens, &szones, &szlens, idx);
    // Remember the boot-routed tids so reconcile only routes NEW/restarted ones.
    for s in 0..idx {
        if s < ROUTED_MAX { unsafe { ROUTED_TIDS[s] = tids[s]; ROUTED_N = s + 1; } }
    }
    e::log(0xEF07); // INIT_RS_ROUTED_NAME_SESSIONS
    // Now that every child is wired (A-class caps + named sessions), release them.
    for s in 0..idx { let _ = e::start_task(tids[s]); }
    e::log(0xEF08); // INIT_RS_STARTED_ALL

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
    let mut rzone = [[0u8; 40]; MAXS];
    let mut rzlen = [0usize; MAXS];
    let mut rifaces = [[manifest::Iface { ty: 0, arg: 0 }; manifest::MAX_IFACES]; MAXS];
    let mut rifn = [0usize; MAXS];
    let mut rtid = [0usize; MAXS];
    let mut nalive = 0usize;
    // Seed from the first pass: re-parse names + explicit interfaces to record them.
    let _ = parse(buf, |svc: Service| {
        if nalive >= MAXS { return; }
        let n = core::cmp::min(svc.name.len(), 40);
        for k in 0..n { rname[nalive][k] = svc.name[k]; }
        rlen[nalive] = n;
        let zn = core::cmp::min(svc.zone.len(), 40);
        for k in 0..zn { rzone[nalive][k] = svc.zone[k]; }
        rzlen[nalive] = zn;
        let nn = core::cmp::min(svc.ifaces.len(), manifest::MAX_IFACES);
        for k in 0..nn { if let Some(it) = svc.ifaces.get(k) { rifaces[nalive][k] = it; } }
        rifn[nalive] = nn;
        rtid[nalive] = if nalive < idx { tids[nalive] } else { 0 };
        nalive += 1;
    });

    const RECONCILE: u64 = 1001; // re-read the manifest region and converge
    const SWITCH: u64 = 1002;    // apply a staged manifest (from the control page)
    const ROLLBACK: u64 = 1003;  // restore the previous generation, then converge
    const CREATE_ZONE: u64 = 1004;  // dynamic zone: fragment SharedPage cap + mgr path id
    const DESTROY_ZONE: u64 = 1005; // kill a dynamically created zone's manager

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
    let ctl_page = e::cap_slot_named(e::CAP_SHAREDPAGE, b"manifest-ctl").and_then(|s| e::map_shared(s)); // staged manifest

    // Resident supervisor loop. It watches TWO event sources without blocking on
    // one: the control endpoint (RECONCILE/SWITCH/ROLLBACK) and the fault
    // notification. Both are polled non-blockingly, then we sleep a tick. This
    // closes the fault-supervision loop: a crashed service is KILLED and RESPAWNED
    // via reconcile() (which re-applies the same explicit-interface grants as at
    // boot), instead of being left parked in ST_FAULTED forever.
    loop {
        // --- 1) Reap + classify faulted services. A supervised service's fault is
        // delivered on the fault endpoint as a one-shot Call carrying its tid as
        // the message badge; we kill it here and set rtid=0 so the reconcile pass
        // below sees it as "desired but not running" and respawns it.
        let now = e::clock_ticks();
        loop {
            let mut fw = [0u64; 4];
            if fault_ep_id == 0 || e::recvv_nb(fault_ep_id, &mut fw) == 0 { break; }
            let ftid = e::msg_badge() as usize;
            let mut a = 0usize;
            let mut found = false;
            while a < nalive {
                let t = rtid[a];
                if t != 0 && t == ftid {
                    found = true;
                    // Storm check keyed by NAME (stable across reconcile reordering).
                    let n = &rname[a][..rlen[a]];
                    let (mut cnt, mut win) = restart_state(n);
                    if cnt == 0 || now.wrapping_sub(win) > RESTART_WINDOW {
                        cnt = 0; win = now;
                    }
                    cnt += 1;
                    set_restart_state(n, cnt, win);
                    let _ = e::task_kill(t);
                    rtid[a] = 0; // mark slot free; reconcile will respawn (or give up)
                    if cnt > RESTART_MAX {
                        mark_failed(n);
                        e::log(0xEF30 | ((cnt as u64 & 0xffff) << 16)); // RESTART_GAVE_UP n
                    } else {
                        e::log(0xEF31 | ((cnt as u64 & 0xffff) << 16)); // RESTARTING n
                    }
                    break;
                }
                a += 1;
            }
            if !found && ftid != 0 { let _ = e::task_kill(ftid); }
        }

        // --- 2) Control: drain the control endpoint non-blockingly. ---
        loop {
            let mut w = [0u64; 1];
            if e::recvv_nb(unsafe { CTL_EP_ID }, &mut w) == 0 { break; }
            match w[0] & 0xffff_ffff {
                RECONCILE => {
                    if let Some(mb) = e::region_map(manifest_slot) {
                        nalive = reconcile(e::slice_at(mb, mlen), &mut rname, &mut rlen, &mut rzone, &mut rzlen, &mut rifaces, &mut rifn, &mut rtid, nalive, notif);
                        e::log(0xEF04 | ((nalive as u64) << 16));
                    }
                }
                SWITCH => {
                    if let (Some(mb), Some(cp)) = (e::region_map(manifest_slot), ctl_page) {
                        let l = manifest_len_at(cp);
                        // Validate the staged manifest before copying: magic + a
                        // successful parse of every service and zone record. A bad
                        // stage (or a too-large page) is rejected with NO partial
                        // copy into the live manifest region (two-phase apply).
                        let staged_ok = l > 24 && l <= mlen && {
                            let buf = e::slice_at(cp, l);
                            manifest::parse(buf, |_s: manifest::Service| {}).is_ok()
                                && manifest::parse_zones(buf, |_z: manifest::Zone| {}).is_ok()
                        };
                        if staged_ok {
                            e::slice_at_mut(mb, l).copy_from_slice(&e::slice_at(cp, l));
                            nalive = reconcile(e::slice_at(mb, mlen), &mut rname, &mut rlen, &mut rzone, &mut rzlen, &mut rifaces, &mut rifn, &mut rtid, nalive, notif);
                            e::log(0xEF05 | ((nalive as u64) << 16));
                        } else {
                            e::log(0xEF09); // SWITCH_REJECTED (bad staged manifest)
                        }
                    }
                }
                ROLLBACK => {
                    if let Some(mb) = e::region_map(manifest_slot) {
                        e::slice_at_mut(mb, gen1_len).copy_from_slice(&gen1[..gen1_len]);
                        nalive = reconcile(e::slice_at(mb, mlen), &mut rname, &mut rlen, &mut rzone, &mut rzlen, &mut rifaces, &mut rifn, &mut rtid, nalive, notif);
                        e::log(0xEF06 | ((nalive as u64) << 16));
                    }
                }
                CREATE_ZONE => {
                    let r = do_create_zone(notif);
                    e::log(0xEF63 | ((r & 0xffff) << 16));
                }
                DESTROY_ZONE => {
                    // zone id encoded in the upper 32 bits of the control word.
                    let r = do_destroy_zone(w[0] >> 32);
                    e::log(0xEF64 | ((r & 0xffff) << 16));
                }
                _ => {}
            }
        }

        // --- 3) Converge every tick: respawn any desired-but-not-running service
        // (this is what actually restarts a faulted-and-killed one). Idempotent;
        // stops when a pass changes nothing. ---
        loop {
            let before = nalive;
            if let Some(mb) = e::region_map(manifest_slot) {
                nalive = reconcile(e::slice_at(mb, mlen), &mut rname, &mut rlen, &mut rzone, &mut rzlen, &mut rifaces, &mut rifn, &mut rtid, nalive, notif);
            }
            if nalive == before { break; }
        }

        e::sleep(1);
    }
}

/// Restart-storm protection state, keyed by service NAME (stable across the
/// reconcile pass reordering the running set). Small fixed table — a system does
/// not run more than MAX_SERVICES restartable names.
const RESTART_MAX: u32 = 5;        // give up after this many faults...
const RESTART_WINDOW: u64 = 500;   // ...within ~5 s (500 ticks at 100 Hz)
struct RestartEntry { name: [u8; 40], len: usize, count: u32, window: u64, failed: bool }
static mut RESTART: [Option<RestartEntry>; manifest::MAX_SERVICES] = [const { None }; manifest::MAX_SERVICES];

fn restart_slot(name: &[u8]) -> Option<usize> {
    // Find an existing entry for `name`, else the first free slot.
    // SAFETY: single-threaded init; statics accessed only here.
    unsafe {
        let mut free = None;
        for i in 0..RESTART.len() {
            match &RESTART[i] {
                Some(e) if e.len == name.len() && e.name[..e.len] == *name => return Some(i),
                None => { if free.is_none() { free = Some(i); } }
                _ => {}
            }
        }
        free
    }
}

fn restart_state(name: &[u8]) -> (u32, u64) {
    if let Some(i) = restart_slot(name) {
        // SAFETY: single-threaded init.
        unsafe {
            if let Some(e) = &RESTART[i] {
                return (e.count, e.window);
            }
        }
    }
    (0, 0)
}

fn set_restart_state(name: &[u8], count: u32, window: u64) {
    if let Some(i) = restart_slot(name) {
        let mut n = [0u8; 40];
        let l = core::cmp::min(name.len(), 40);
        n[..l].copy_from_slice(&name[..l]);
        // SAFETY: single-threaded init.
        unsafe {
            let prev_failed = RESTART[i].as_ref().map(|e| e.failed).unwrap_or(false);
            RESTART[i] = Some(RestartEntry { name: n, len: l, count, window, failed: prev_failed });
        }
    }
}

fn mark_failed(name: &[u8]) {
    if let Some(i) = restart_slot(name) {
        // SAFETY: single-threaded init.
        unsafe {
            if let Some(e) = RESTART[i].as_mut() { e.failed = true; }
        }
    }
}

fn is_failed(name: &[u8]) -> bool {
    if let Some(i) = restart_slot(name) {
        // SAFETY: single-threaded init.
        unsafe { return RESTART[i].as_ref().map(|e| e.failed).unwrap_or(false); }
    }
    false
}

/// Byte length of a manifest buffer at `base` (walks the records).
/// MUST match `manifest::parse`'s wire layout (VERSION 1):
///   header: [magic][version][n_services]
///   per service: [name_len][name pad8][path_len][path pad8][need][flags]
///     [n_ifaces] n_ifaces x [ [name_len][name pad8][arg] ]  (NAMED interfaces)
///     provides: [count] count x [len][bytes pad8]
///     wants:    [count] count x [len][bytes pad8]
///     [elf_len][elf pad8]  (PATH_MARKER => path service, no elf bytes)
/// The previous walker assumed the OLD layout ([n_ifaces] x u64 tags, no
/// provides/wants), so on a v1 manifest it ran into the ELF/name bytes and
/// produced a wild offset; init then faulted reading the generation snapshot
/// (riscv net/simplefetch: tid=4 store fault in manifest_len_at).
fn manifest_len_at(base: usize) -> usize {
    let p = base as *const u8;
    // v1 has no zone field; v2 inserts [zone_len][zone pad8] after the name.
    let ver = unsafe { r64m(p, 8) };
    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
    let cnt = unsafe { r64m(p, 16) } as usize;
    let mut off = 24usize;
    for _ in 0..cnt {
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        let nl = unsafe { r64m(p, off) } as usize; off += 8;
        off += (nl + 7) & !7;
        if ver >= 2 {
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let zl = unsafe { r64m(p, off) } as usize; off += 8;
            off += (zl + 7) & !7;
        }
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        let pl = unsafe { r64m(p, off) } as usize; off += 8;
        off += (pl + 7) & !7;
        off += 16; // need + flags
        // Named interface list: each entry is [name_len][name pad8][arg u64].
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        let nif = unsafe { r64m(p, off) } as usize; off += 8;
        for _ in 0..nif {
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let il = unsafe { r64m(p, off) } as usize; off += 8;
            off += (il + 7) & !7;
            off += 8; // arg word
        }
        // provides / wants name lists.
        for _ in 0..2 {
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let n = unsafe { r64m(p, off) } as usize; off += 8;
            for _ in 0..n {
                // SAFETY: single-threaded no_std static or kernel-mapped memory access.
                let l = unsafe { r64m(p, off) } as usize; off += 8;
                off += (l + 7) & !7;
            }
        }
        // SAFETY: single-threaded no_std static or kernel-mapped memory access.
        let el = unsafe { r64m(p, off) }; off += 8;
        if el != u64::MAX { off += ((el as usize) + 7) & !7; }
    }
    if ver >= 3 {
        // v3 zones section: [count] then per zone [name][cfg][manager], each
        // length-prefixed + pad8. Bounded by the manifest region so a malformed
        // count cannot walk past the page.
        let nz = unsafe { r64m(p, off) } as usize;
        if nz <= manifest::MAX_SERVICES {
            let mut o2 = off + 8;
            let mut ok = true;
            for _ in 0..nz {
                for _ in 0..3 {
                    let l = unsafe { r64m(p, o2) } as usize;
                    if l > manifest::MAX_NAME || o2 + 8 + ((l + 7) & !7) > 65536 { ok = false; break; }
                    o2 += 8 + ((l + 7) & !7);
                }
                if !ok { break; }
            }
            if ok { return o2; }
        }
    }
    off
}
#[inline]
fn r64m(p: *const u8, off: usize) -> u64 {
    // Caller passes a mapped manifest page; read 8 LE bytes.
    e::rd_u64(e::slice_at(p as usize, off + 8), off)
}


// ---- Dynamic zones (CREATE_ZONE / DESTROY_ZONE) ---------------------------
// A zone can be created at runtime just like `docker run`: the caller holds the
// zone-admin cap (SEND to this control endpoint, granted by manifest iface
// ZONE_ADMIN) and passes a SharedPage carrying
//   [u64 name_len][zone name pad8][u64 frag_len][fragment pad8]
// as the transferred cap of the message. init copies it into a private
// SharedRegion ("zone-cfg"), spawns /bin/zonemgr with that region + fs-open, and
// starts it. The manager's services are its children, so DESTROY_ZONE just kills
// the manager and the kernel's subtree-kill reclaims the whole zone.
const MAX_DYN_ZONES: usize = 8;
#[derive(Clone, Copy)]
struct DynZone { used: bool, name: [u8; 32], nlen: usize, mgr_tid: usize }
const EMPTY_DZ: DynZone = DynZone { used: false, name: [0; 32], nlen: 0, mgr_tid: 0 };
static mut DYN_ZONES: [DynZone; MAX_DYN_ZONES] = [EMPTY_DZ; MAX_DYN_ZONES];

fn do_create_zone(notif: usize) -> u64 {
    // Fragment page delivered with the control message (installed by recv).
    let src_slot = e::last_cap_slot();
    if src_slot < 0 { return u64::MAX; }
    let src_va = match e::map_shared(src_slot as usize) { Some(v) => v, None => return u64::MAX };
    let name_len = unsafe { core::ptr::read_unaligned(src_va as *const u64) } as usize;
    if name_len > 31 { return u64::MAX; }
    let hdr = 8 + ((name_len + 7) & !7);
    let flen = unsafe { core::ptr::read_unaligned((src_va + hdr) as *const u64) } as usize;
    if flen == 0 || flen > 3900 { return u64::MAX; }
    let total = hdr + 8 + ((flen + 7) & !7);
    let pages = ((total + 4095) / 4096) as u64;
    let rgn = match e::region_create_scatter(pages) { Some(r) => r, None => return u64::MAX };
    let dst_va = match e::region_map(rgn) { Some(v) => v, None => return u64::MAX };
    unsafe {
        let sp = src_va as *const u8;
        let dp = dst_va as *mut u8;
        for k in 0..total { *dp.add(k) = *sp.add(k); }
    }
    let img = match load_from_fs(b"/bin/zonemgr") { Some(i) => i, None => return u64::MAX };
    let t = match e::spawn_suspended(img) { Some(t) => t, None => return u64::MAX };
    let _ = e::set_fault_endpoint(t, Some(notif));
    let _ = e::cap_mint_at(rgn, t, e::named_slot(b"zone-cfg"), e::CAP_READ | e::CAP_WRITE, 0);
    if let Some(se) = e::cap_slot_named(e::CAP_ENDPOINT, manifest::endpoint::INIT_FS_REQ) {
        let _ = e::cap_mint_at(se, t, e::named_slot(manifest::iface_name(manifest::iface::FS_OPEN_SEND).as_bytes()), e::CAP_SEND | e::CAP_GRANT, 0);
    }
    // Per-zone network: give the dynamic zone manager SEND on the netstack
    // session OPEN endpoint (it forwards a badged copy) and on the ACL policy
    // endpoint (it registers its zone's allowed ports).
    unsafe {
        if NET_OPEN >= 0 { let _ = e::cap_mint_at(NET_OPEN as usize, t, e::named_slot(b"net-open-send"), e::CAP_SEND | e::CAP_GRANT, 0); }
        if NET_POLICY >= 0 { let _ = e::cap_mint_at(NET_POLICY as usize, t, e::named_slot(b"net-policy-send"), e::CAP_SEND | e::CAP_GRANT, 0); }
    }
    let _ = e::start_task(t);
    let mut slot = None;
    for i in 0..MAX_DYN_ZONES { if !unsafe { DYN_ZONES[i] }.used { slot = Some(i); break; } }
    let Some(s) = slot else { let _ = e::task_kill(t); return u64::MAX };
    unsafe {
        let mut name = [0u8; 32];
        let sp = (src_va + 8) as *const u8;
        for k in 0..name_len { name[k] = *sp.add(k); }
        DYN_ZONES[s] = DynZone { used: true, name, nlen: name_len, mgr_tid: t };
    }
    (s + 1) as u64
}

fn do_destroy_zone(id: u64) -> u64 {
    if id == 0 || id as usize > MAX_DYN_ZONES { return 0; }
    let s = (id as usize) - 1;
    let dz = unsafe { DYN_ZONES[s] };
    if !dz.used { return 0; }
    let _ = e::task_kill(dz.mgr_tid);
    unsafe { DYN_ZONES[s].used = false; DYN_ZONES[s].mgr_tid = 0; }
    1
}

/// Converge the running set to the manifest's desired set:
///   - service in manifest but not running  -> load from VFS + spawn + grant
///   - running but no longer in manifest     -> task_kill
/// Matching is by (name, role). Returns the new number of alive services.
fn reconcile(
    mbuf: &[u8],
    rname: &mut [[u8; 40]; manifest::MAX_SERVICES],
    rlen: &mut [usize; manifest::MAX_SERVICES],
    rzone: &mut [[u8; 40]; manifest::MAX_SERVICES],
    rzlen: &mut [usize; manifest::MAX_SERVICES],
    rifaces: &mut [[manifest::Iface; manifest::MAX_IFACES]; manifest::MAX_SERVICES],
    rifn: &mut [usize; manifest::MAX_SERVICES],
    rtid: &mut [usize; manifest::MAX_SERVICES],
    mut nalive: usize,
    notif: usize,
) -> usize {
    use manifest::Service;
    // Build the desired set. Identity is (zone, name): two zones may declare a
    // service with the same name and they are distinct instances.
    let mut dna = [[0u8; 40]; manifest::MAX_SERVICES];   // logical NAMEs (identity)
    let mut dlen = [0usize; manifest::MAX_SERVICES];
    let mut dzone = [[0u8; 40]; manifest::MAX_SERVICES]; // zone names (identity)
    let mut dzlen = [0usize; manifest::MAX_SERVICES];
    let mut dpath = [[0u8; 40]; manifest::MAX_SERVICES];  // fs PATHs (location)
    let mut dplen = [0usize; manifest::MAX_SERVICES];
    let mut difaces = [[manifest::Iface { ty: 0, arg: 0 }; manifest::MAX_IFACES]; manifest::MAX_SERVICES];
    let mut difn = [0usize; manifest::MAX_SERVICES];
    let mut dpersist = [false; manifest::MAX_SERVICES];
    let mut dnd = 0usize;
    let _ = parse(mbuf, |svc: Service| {
        if dnd >= manifest::MAX_SERVICES { return; }
        let n = core::cmp::min(svc.name.len(), 40);
        for k in 0..n { dna[dnd][k] = svc.name[k]; }
        dlen[dnd] = n;
        let zn = core::cmp::min(svc.zone.len(), 40);
        for k in 0..zn { dzone[dnd][k] = svc.zone[k]; }
        dzlen[dnd] = zn;
        // path (falls back to name)
        let p = if svc.path.is_empty() { svc.name } else { svc.path };
        let pl = core::cmp::min(p.len(), 40);
        for k in 0..pl { dpath[dnd][k] = p[k]; }
        dplen[dnd] = pl;
        // Snapshot the explicit interface list (the borrowed view dies with parse).
        let nn = core::cmp::min(svc.ifaces.len(), manifest::MAX_IFACES);
        for k in 0..nn {
            if let Some(it) = svc.ifaces.get(k) { difaces[dnd][k] = it; }
        }
        difn[dnd] = nn;
        dpersist[dnd] = svc.persist;
        dnd += 1;
    });

    // 1) Kill running services no longer desired.
    let mut i = 0usize;
    while i < nalive {
        let mut keep = false;
        for d in 0..dnd {
            if dlen[d] == rlen[i] && dna[d][..dlen[d]] == rname[i][..rlen[i]]
                && dzlen[d] == rzlen[i] && dzone[d][..dzlen[d]] == rzone[i][..rzlen[i]] {
                keep = true; break;
            }
        }
        if !keep {
            let _ = e::task_kill(rtid[i]);
            // compact
            let last = nalive - 1;
            rname[i] = rname[last]; rlen[i] = rlen[last];
            rzone[i] = rzone[last]; rzlen[i] = rzlen[last];
            rifaces[i] = rifaces[last]; rifn[i] = rifn[last]; rtid[i] = rtid[last];
            nalive -= 1;
            continue; // re-check index i (now old last)
        }
        i += 1;
    }

    // 2) Spawn desired services not yet running.
    for d in 0..dnd {
        let mut running = false;
        for a in 0..nalive {
            if rlen[a] == dlen[d] && rname[a][..rlen[a]] == dna[d][..dlen[d]]
                && rzlen[a] == dzlen[d] && rzone[a][..rzlen[a]] == dzone[d][..dzlen[d]]
                && rtid[a] != 0 {
                running = true; break;
            }
        }
        if running || nalive >= manifest::MAX_SERVICES {
            continue;
        }
        // Respect restart-storm protection: a service that faulted too often is
        // marked failed and NOT respawned until a fresh generation (SWITCH/ROLLBACK
        // rewrites the manifest) clears its state.
        if is_failed(&dna[d][..dlen[d]]) {
            continue;
        }
        let path = &dpath[d][..dplen[d]];
        if let Some(img) = load_from_fs(path) {
            if let Some(t) = e::spawn_suspended(img) {
                let _ = e::set_fault_endpoint(t, Some(notif));
                // Grant exactly the explicit interfaces this service declared, THEN
                // release it (no run-before-wired race). NOTE: named-session (v0.1
                // provides/wants) rewiring on restart is a follow-up; A-class caps
                // are re-applied here.
                for k in 0..difn[d] { wire_iface(difaces[d][k].ty, difaces[d][k].arg, t); }
                let _ = e::start_task(t);
                // Reuse a dead slot for the SAME name (a restarted service) instead
                // of appending a duplicate; otherwise append.
                let mut slot = None;
                for a in 0..nalive {
                    if rtid[a] == 0 && rlen[a] == dlen[d] && rname[a][..rlen[a]] == dna[d][..dlen[d]]
                        && rzlen[a] == dzlen[d] && rzone[a][..rzlen[a]] == dzone[d][..dzlen[d]] {
                        slot = Some(a); break;
                    }
                }
                let s = match slot { Some(a) => a, None => { let a = nalive; nalive += 1; a } };
                rname[s] = dna[d];
                rlen[s] = dlen[d];
                rzone[s] = dzone[d];
                rzlen[s] = dzlen[d];
                rifaces[s] = difaces[d];
                rifn[s] = difn[d];
                rtid[s] = t;
            }
        }
    }
    // 3) Named-session routing for newly started/restarted services. A service
    // whose tid is not yet in the routed table gets its provides/wants wired now
    // (registry endpoints are reused, so existing peers keep their caps).
    {
        let mut a = 0usize;
        while a < nalive {
            let t = rtid[a];
            if t != 0 {
                let mut seen = false;
                let n = unsafe { ROUTED_N };
                for r in 0..n { if unsafe { ROUTED_TIDS[r] } == t { seen = true; break; } }
                if !seen {
                    route_one_service(mbuf, rname, rlen, rzone, rzlen, rtid, nalive, a);
                    if n < ROUTED_MAX { unsafe { ROUTED_TIDS[n] = t; ROUTED_N = n + 1; } }
                }
            }
            a += 1;
        }
    }
    let _ = dpersist;
    nalive
}

const ROUTED_MAX: usize = 64;
static mut ROUTED_TIDS: [usize; ROUTED_MAX] = [0; ROUTED_MAX];
static mut ROUTED_N: usize = 0;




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
    // Open one fs session (lazily, once) and reuse it to load every image.
    let r = {
        let sess = unsafe {
            if FS_SESSION.is_none() {
                FS_SESSION = e::FsSession::open(fs_open_ep());
            }
            (*core::ptr::addr_of!(FS_SESSION)).as_ref()
        };
        match sess {
            Some(sess) => sess.read_all(path),
            None => None,
        }
    };
    let (buf, len) = r?;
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
/// The single, authoritative role -> capability-layout wiring. Returns true if
/// the role was handled (caller then skips generic needs), false if role == NONE.
/// Both the spawn path (grant) and the reconcile path (was grant_role) call this,
/// so INPUT/NETCLIENT/FETCH/VMM/NET are wired identically everywhere.
/// Wire ONE typed capability interface into `target`. This is the single
/// implementation keyed by INTERFACE TYPE (not component identity): what a
/// component is called never matters here, only which interfaces it requested.
/// Interface types and the role->interface table live in `manifest::iface` /
/// `manifest::role_ifaces` (Phase 1 of the role->session migration).
/// Build a scratch-page capability name: "scratch-page-rw.<k>" (k = 0..N), and
/// return it as a &[u8] over a stack buffer.
fn scratch_name(k: u32) -> &'static [u8] {
    // Leak-free: write into a static ring keyed by k (k < 64 in practice).
    static mut BUF: [[u8; 20]; 64] = [[0u8; 20]; 64];
    let base = b"scratch-page-rw.";
    let idx = (k as usize) & 63;
    // SAFETY: init is single-threaded; distinct k -> distinct buffer.
    unsafe {
        let b = &mut BUF[idx];
        let mut n = 0usize;
        for &c in base.iter() { b[n] = c; n += 1; }
        if k >= 10 { b[n] = b'0' + (k / 10) as u8; n += 1; }
        b[n] = b'0' + (k % 10) as u8; n += 1;
        core::slice::from_raw_parts(b.as_ptr(), n)
    }
}

fn wire_iface(ty: u16, arg: u32, target: usize) {
    use manifest::iface as I;
    match ty {
        I::GPU_DEVICE => { let _ = e::cap_mint_at(unsafe { CAP[5] }, target, e::named_slot(manifest::iface_name(I::GPU_DEVICE).as_bytes()), e::CAP_READ | e::CAP_WRITE, 0); }
        I::FRAMEBUFFER_RW => { let _ = e::cap_mint_at(unsafe { CAP[1] }, target, e::named_slot(manifest::iface_name(I::FRAMEBUFFER_RW).as_bytes()), e::CAP_READ | e::CAP_WRITE, 0); }
        I::DISPLAY_NOTIF_RECV => { let _ = e::cap_mint_at(unsafe { CAP[3] }, target, e::named_slot(manifest::iface_name(I::DISPLAY_NOTIF_RECV).as_bytes()), e::CAP_RECV, 0); }
        I::DISPLAY_NOTIF_SEND => { let _ = e::cap_mint_at(unsafe { CAP[3] }, target, e::named_slot(manifest::iface_name(I::DISPLAY_NOTIF_SEND).as_bytes()), e::CAP_SEND, 0); }
        I::INPUT_DEVICE => { let _ = e::cap_mint_at(unsafe { CAP[6] }, target, e::named_slot(manifest::iface_name(I::INPUT_DEVICE).as_bytes()), e::CAP_READ | e::CAP_WRITE, 0); }
        I::SCRATCH_PAGE_RW => {
            // N scratch pages, each name-tagged "scratch-page-rw.N" so a service
            // resolves them by name (0,1,..) instead of by table position.
            let n = if arg == 0 { 1 } else { arg };
            for k in 0..n {
                if let Some(q) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                    let nm = scratch_name(k);
                    let _ = e::cap_mint_at(q, target, e::named_slot(nm), e::CAP_READ | e::CAP_WRITE, 0);
                }
            }
        }
        I::INPUT_CFG_PAGE => {
            if let Some(cfg) = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) {
                if let Some(cv) = e::map_shared(cfg) {
                    let f = e::slice_at_mut(cv, 32);
                    for k in 0..8 { f[8 + k] = 0; }
                    f[8] = 1; // persistent
                    for k in 0..8 { f[16 + k] = 0; } // slot index (keyboard => 0)
                }
                let _ = e::cap_mint_at(cfg, target, e::named_slot(manifest::iface_name(I::INPUT_CFG_PAGE).as_bytes()), e::CAP_READ, 0);
            }
        }
        I::INPUT_RING_RW => { let _ = e::cap_mint_at(unsafe { CAP[2] }, target, e::named_slot(manifest::iface_name(I::INPUT_RING_RW).as_bytes()), e::CAP_READ | e::CAP_WRITE, 0); }
        I::IRQ_NOTIF_RECV => {
            if let Some(irq) = e::create_notification(0x0f | e::CAP_GRANT) {
                let _ = e::cap_mint_at(irq, target, e::named_slot(manifest::iface_name(I::IRQ_NOTIF_RECV).as_bytes()), e::CAP_RECV, 0);
            }
        }
        I::INPUT_NOTIF_SEND => { let _ = e::cap_mint_at(unsafe { CAP[4] }, target, e::named_slot(manifest::iface_name(I::INPUT_NOTIF_SEND).as_bytes()), e::CAP_SEND, 0); }
        I::INPUT_NOTIF_RECV => { let _ = e::cap_mint_at(unsafe { CAP[4] }, target, e::named_slot(manifest::iface_name(I::INPUT_NOTIF_RECV).as_bytes()), e::CAP_RECV, 0); }
        I::CLIENT_EP_SEND => { let ep = unsafe { CLIENT_EP }; if ep >= 0 { let _ = e::cap_mint_at(ep as usize, target, e::named_slot(manifest::iface_name(I::CLIENT_EP_SEND).as_bytes()), e::CAP_SEND, 0); } }
        I::CLIENT_EP_RECV => { let ep = unsafe { CLIENT_EP }; if ep >= 0 { let _ = e::cap_mint_at(ep as usize, target, e::named_slot(manifest::iface_name(I::CLIENT_EP_RECV).as_bytes()), e::CAP_RECV, 0); } }
        I::NET_DEVICE => { let _ = e::cap_mint_at(unsafe { CAP[7] }, target, e::named_slot(manifest::iface_name(I::NET_DEVICE).as_bytes()), e::CAP_READ | e::CAP_WRITE, 0); }
        I::NET_SESSION_OPEN_RECV => { unsafe { if NET_OPEN >= 0 { let _ = e::cap_mint_at(NET_OPEN as usize, target, e::named_slot(b"net-open-recv"), e::CAP_RECV, 0); } } }
        I::NET_SESSION_OPEN_SEND => {
            // Zone manager: SEND on the netstack session OPEN endpoint (it
            // forwards a badged copy to its zone services).
            unsafe {
                if NET_OPEN >= 0 {
                    let _ = e::cap_mint_at(NET_OPEN as usize, target, e::named_slot(b"net-open-send"), e::CAP_SEND | e::CAP_GRANT, 0);
                }
            }
        }
        I::NET_POLICY_RECV => { unsafe { if NET_POLICY >= 0 { let _ = e::cap_mint_at(NET_POLICY as usize, target, e::named_slot(b"net-policy-recv"), e::CAP_RECV, 0); } } }
        I::NET_POLICY_SEND => {
            unsafe {
                if NET_POLICY >= 0 {
                    let _ = e::cap_mint_at(NET_POLICY as usize, target, e::named_slot(b"net-policy-send"), e::CAP_SEND | e::CAP_GRANT, 0);
                }
            }
        }
        I::TCP_REQ_SEND => { unsafe { if NET_REQ >= 0 { let _ = e::cap_mint_at(NET_REQ as usize, target, e::named_slot(manifest::iface_name(I::TCP_REQ_SEND).as_bytes()), e::CAP_SEND, 0); } } }
        I::TCP_REP_RECV => { unsafe { if NET_REP >= 0 { let _ = e::cap_mint_at(NET_REP as usize, target, e::named_slot(manifest::iface_name(I::TCP_REP_RECV).as_bytes()), e::CAP_RECV, 0); } } }
        I::TCP_REQ_RECV => { unsafe { if NET_REQ >= 0 { let _ = e::cap_mint_at(NET_REQ as usize, target, e::named_slot(manifest::iface_name(I::TCP_REQ_RECV).as_bytes()), e::CAP_RECV, 0); } } }
        I::TCP_REP_SEND => { unsafe { if NET_REP >= 0 { let _ = e::cap_mint_at(NET_REP as usize, target, e::named_slot(manifest::iface_name(I::TCP_REP_SEND).as_bytes()), e::CAP_SEND, 0); } } }
        I::FS_CTL_PAGE_RW => {
            let fs_slot = unsafe { FS_PAGE_SLOT };
            if fs_slot >= 0 { let _ = e::cap_mint_at(fs_slot as usize, target, e::named_slot(manifest::iface_name(I::FS_CTL_PAGE_RW).as_bytes()), e::CAP_READ | e::CAP_WRITE, 0); }
        }
        I::BLK_DATA_RW => {
            // The shared block-DMA page, named "blk-data" (the name the block driver
            // and the fs server both resolve via cap_slot_named(CAP_SHAREDPAGE,...)).
            // Prefer the boot-provided blk-data cap (FS_PAGE_SLOT); on base-linux init
            // mints blk-data itself (CAP[8]), so fall back to that slot.
            let blk_slot = unsafe { if FS_PAGE_SLOT >= 0 { FS_PAGE_SLOT as usize } else { CAP[8] } };
            let _ = e::cap_mint_at(blk_slot, target, e::named_slot(b"blk-data"), e::CAP_READ | e::CAP_WRITE, 0);
        }
        I::FS_OPEN_SEND => {
            // Grant the client the fs server's OPEN endpoint (SEND|GRANT) so it can
            // open a per-client session and pass its own reply-endpoint cap.
            if let Some(se) = e::cap_slot_named(e::CAP_ENDPOINT, manifest::endpoint::INIT_FS_REQ) {
                let _ = e::cap_mint_at(se as usize, target, e::named_slot(manifest::iface_name(I::FS_OPEN_SEND).as_bytes()), e::CAP_SEND | e::CAP_GRANT, 0);
            }
        }
        I::GUEST_RAM_REGION => {
            let g = unsafe { VMM_GUEST_REGION };
            if g >= 0 { let _ = e::cap_mint_at(g as usize, target, e::named_slot(manifest::iface_name(I::GUEST_RAM_REGION).as_bytes()), e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, 0); }
        }
        I::DISK_REGION => {
            let d = unsafe { VMM_DISK_REGION };
            if d >= 0 { let _ = e::cap_mint_at(d as usize, target, e::named_slot(manifest::iface_name(I::DISK_REGION).as_bytes()), e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT, 0); }
        }
        I::ZONE_ADMIN => {
            // Zone-admin authority: the SEND cap to init's control endpoint
            // ("init-ctl"), which lets the holder send CREATE_ZONE/DESTROY_ZONE.
            // Only manifest-declared services get it; no privilege amplification
            // is possible because init only ever grants caps it already holds.
            let ctl = unsafe { CTL_EP_ID };
            if ctl != 0 {
                if let Some(slot) = e::cap_slot_named(e::CAP_ENDPOINT, manifest::endpoint::INIT_CTL) {
                    let _ = e::cap_mint_at(slot, target, e::named_slot(manifest::endpoint::INIT_CTL), e::CAP_SEND, 0);
                }
                let _ = ctl;
            }
        }
        _ => {}
    }
}

/// Wire a service's declared interface list into `target` (the seL4-capDL/Genode
/// model: each service states exactly the interfaces it needs, and init grants
/// precisely those). Returns true if the service declared any interfaces.
fn wire_ifaces(ifaces: manifest::Ifaces, target: usize) -> bool {
    let mut any = false;
    for it in ifaces {
        wire_iface(it.ty, it.arg, target);
        any = true;
    }
    any
}

/// init-side name registry entry for a provided service session (B-class).
struct NamedSess { name: [u8; 32], len: usize, ep: usize } // ep = endpoint cap slot (provider RECV)
const EMPTY_NS: NamedSess = NamedSess { name: [0u8; 32], len: 0, ep: usize::MAX };

/// Pass 1b: mint and route NAMED service sessions (v0.1 `provides`/`wants`).
/// init does NOT understand the protocol; it only connects endpoints BY NAME.
fn route_provides_wants(buf: &[u8], tids: &[usize; MAX_SVC], snames: &[[u8; 32]; MAX_SVC], slens: &[usize; MAX_SVC], szones: &[[u8; 32]; MAX_SVC], szlens: &[usize; MAX_SVC], idx: usize) {
    // Zone-aware named sessions (easy-os-userland#3):
    //   - A provider registers (zone, name).
    //   - A consumer's want "name" resolves ONLY to a provider in the SAME zone
    //     (default: zones share nothing across the boundary).
    //   - A cross-zone edge is explicit: want "zone::name" resolves to the provider
    //     of "name" in "zone" (the manifest declares the edge, init wires it).
    let mut reg = [EMPTY_NS; manifest::MAX_SERVICES];
    let mut nreg = 0usize;
    let mut rzone = [[0u8; 32]; manifest::MAX_SERVICES];
    let mut rzlen = [0usize; manifest::MAX_SERVICES];

    // (a) PROVIDES: for each provider, mint one endpoint pair per provided name.
    // The provider gets the RECV side (it serves); init keeps the cap to forward.
    let _ = manifest::parse(buf, |svc: manifest::Service| {
        let t = match find_tid_by_name_zone(&svc.zone, &svc.name, tids, snames, slens, szones, szlens, idx) { Some(t) => t, None => return };
        for k in 0..svc.provides.len() {
            let nm = match svc.provides.get(k) { Some(x) => x, None => continue };
            if nreg >= reg.len() || nm.len() > 32 { continue; }
            let ep_slot = match e::create_endpoint(e::CAP_READ | e::CAP_WRITE | e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
                Some(s) => s, None => continue,
            };
            // Provider serves: give it RECV|GRANT on the shared endpoint cap.
            let _ = e::cap_mint_at(ep_slot, t, e::named_slot(nm), e::CAP_RECV | e::CAP_GRANT, 0);
            let mut name = [0u8; 32];
            name[..nm.len()].copy_from_slice(nm);
            reg[nreg] = NamedSess { name, len: nm.len(), ep: ep_slot };
            let zl = core::cmp::min(svc.zone.len(), 32);
            rzone[nreg][..zl].copy_from_slice(&svc.zone[..zl]);
            rzlen[nreg] = zl;
            nreg += 1;
        }
    });

    // (b) WANTS: for each consumer, grant it a SEND cap to each wanted provider's
    // endpoint, in `wants` order (so e::endpoint sees them in order).
    let _ = manifest::parse(buf, |svc: manifest::Service| {
        if svc.wants.is_empty() { return; }
        let tid = match find_tid_by_name_zone(&svc.zone, &svc.name, tids, snames, slens, szones, szlens, idx) { Some(t) => t, None => return };
        for k in 0..svc.wants.len() {
            let want = match svc.wants.get(k) { Some(x) => x, None => continue };
            // Split optional "zone::name" explicit cross-zone edge.
            let (want_zone, want_name) = split_zone_edge(&svc.zone, want);
            let mut found = None;
            for r in 0..nreg {
                if reg[r].len == want_name.len() && &reg[r].name[..reg[r].len] == want_name
                    && rzlen[r] == want_zone.len() && &rzone[r][..rzlen[r]] == want_zone {
                    found = Some(reg[r].ep); break;
                }
            }
            match found {
                Some(ep) => { let _ = e::cap_mint_at(ep, tid, e::named_slot(want_name), e::CAP_SEND, 0); }
                None => { e::log(0xEF2F | ((k as u64 & 0xffff) << 16)); } // WANT_UNRESOLVED k
            }
        }
    });
}

/// Split a `wants` entry into (target zone, session name). "zone::name" is an
/// EXPLICIT cross-zone edge to `zone`; a plain "name" stays in the caller's zone.
fn split_zone_edge<'a>(own_zone: &'a [u8], want: &'a [u8]) -> (&'a [u8], &'a [u8]) {
    let mut i = 0usize;
    while i + 1 < want.len() {
        if want[i] == b':' && want[i + 1] == b':' {
            return (&want[..i], &want[i + 2..]);
        }
        i += 1;
    }
    (own_zone, want)
}

// ---- Persistent named-session registry (for reconcile re-routing) ----------
// route_provides_wants() runs once at boot; when reconcile restarts a service or
// hot-adds one, its named sessions must be wired again. We remember the endpoint
// minted for each (zone, provides-name) and re-grant only for newly started
// services, so repeated reconcile passes never leak endpoints or re-mint.
const REGMAX: usize = 32;
static mut REG_NAME: [[u8; 32]; REGMAX] = [[0u8; 32]; REGMAX];
static mut REG_NLEN: [usize; REGMAX] = [0; REGMAX];
static mut REG_ZONE: [[u8; 32]; REGMAX] = [[0u8; 32]; REGMAX];
static mut REG_ZLEN: [usize; REGMAX] = [0; REGMAX];
static mut REG_EP: [usize; REGMAX] = [usize::MAX; REGMAX];
static mut REG_N: usize = 0;

fn reg_find(zone: &[u8], name: &[u8]) -> Option<usize> {
    let n = unsafe { REG_N };
    for i in 0..n {
        let (l, zl) = unsafe { (REG_NLEN[i], REG_ZLEN[i]) };
        if l == name.len() && zl == zone.len()
            && unsafe { &REG_NAME[i][..l] } == name && unsafe { &REG_ZONE[i][..zl] } == zone {
            return Some(i);
        }
    }
    None
}

/// Wire named sessions for the service at running-set index `idx` (provides +
/// wants), minting registry endpoints lazily. Safe to call on restart: existing
/// registry entries are reused, so clients keep working.
fn route_one_service(mbuf: &[u8], rname: &[[u8; 40]], rlen: &[usize],
                     rzone: &[[u8; 40]], rzlen: &[usize], rtid: &[usize],
                     nalive: usize, idx: usize) {
    let t = rtid[idx];
    if t == 0 { return; }
    let svc_name = &rname[idx][..rlen[idx]];
    let svc_zone = &rzone[idx][..rzlen[idx]];
    let _ = parse(mbuf, |svc: Service| {
        if svc.name != svc_name || svc.zone != svc_zone { return; }
        // PROVIDES: mint once per (zone, name), then grant RECV to this provider.
        for k in 0..svc.provides.len() {
            let nm = match svc.provides.get(k) { Some(x) => x, None => continue };
            if nm.len() > 32 { continue; }
            let ri = match reg_find(svc_zone, nm) {
                Some(i) => i,
                None => {
                    let n = unsafe { REG_N };
                    if n >= REGMAX { continue; }
                    let ep = match e::create_endpoint(e::CAP_READ | e::CAP_WRITE | e::CAP_SEND | e::CAP_RECV | e::CAP_GRANT) {
                        Some(s) => s, None => continue,
                    };
                    unsafe {
                        let l = nm.len(); REG_NAME[n][..l].copy_from_slice(nm); REG_NLEN[n] = l;
                        let zl = svc_zone.len().min(32); REG_ZONE[n][..zl].copy_from_slice(&svc_zone[..zl]); REG_ZLEN[n] = zl;
                        REG_EP[n] = ep; REG_N = n + 1;
                    }
                    n
                }
            };
            let ep = unsafe { REG_EP[ri] };
            let _ = e::cap_mint_at(ep, t, e::named_slot(nm), e::CAP_RECV | e::CAP_GRANT, 0);
        }
        // WANTS: grant SEND for each wanted name (same zone) or "zone::name" edge.
        for k in 0..svc.wants.len() {
            let want = match svc.wants.get(k) { Some(x) => x, None => continue };
            let mut is_edge = false; let mut i = 0usize;
            while i + 1 < want.len() { if want[i] == b':' && want[i + 1] == b':' { is_edge = true; break; } i += 1; }
            let (tz, nm) = if is_edge { (&want[..i], &want[i + 2..]) } else { (svc_zone, want) };
            if let Some(ri) = reg_find(tz, nm) {
                let ep = unsafe { REG_EP[ri] };
                let _ = e::cap_mint_at(ep, t, e::named_slot(nm), e::CAP_SEND, 0);
            } else {
                e::log(0xEF2F | ((k as u64 & 0xffff) << 16));
            }
        }
    });
}

/// Find a spawned service's tid by its (zone, name) identity (linear scan of the
/// running set recorded in Pass 1). Only spawned services are in it, so name
/// routing never targets a service that failed to start.
fn find_tid_by_name_zone(zone: &[u8], want: &[u8], tids: &[usize; MAX_SVC], snames: &[[u8; 32]; MAX_SVC], slens: &[usize; MAX_SVC], szones: &[[u8; 32]; MAX_SVC], szlens: &[usize; MAX_SVC], idx: usize) -> Option<usize> {
    let mut i = 0usize;
    while i < idx {
        if slens[i] == want.len() && &snames[i][..slens[i]] == want
            && szlens[i] == zone.len() && &szones[i][..szlens[i]] == zone {
            return Some(tids[i]);
        }
        i += 1;
    }
    None
}

fn grant(svc: Service, target: usize) {
    // Explicit typed interfaces first (the single source of truth).
    if wire_ifaces(svc.ifaces, target) {
        return;
    }
    // Generic (role-less) needs.
    let n = svc.need;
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

easyrt::easy_entry!(main);
