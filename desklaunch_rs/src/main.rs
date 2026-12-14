//! desklaunch_rs — USERSPACE desktop launcher (replaces kernel desktop_boot).
//!
//! This is the ring-3 replacement for the old in-kernel desktop_boot(): the kernel
//! no longer knows about "desktop". desklaunch discovers the virtio-gpu and
//! virtio-input devices, mints the shared fb region / input ring / notifications,
//! loads the gpu/input/compositor/client programs FROM THE VFS, spawns them, and
//! wires their capabilities in the exact by-kind order each service expects.
//!
//! It runs as a persistent supervisor (like init). Everything it needs is
//! mechanism the kernel already exposes to any ring-3 task: SYS_PLATFORM_DEVICE,
//! SYS_DEVICE_MAP, shared pages/regions, notifications, spawn, cap_copy.
//!
//! Cap layout (by kind+order, discovered):
//!   SharedPage#0 = VFS data page (shared with the easyfs server)
//!   SharedPage#1 = this launcher's startup/scratch page (unused here)
//! Endpoints (by id): fs ep50/51.
//!
//! Usage: booted as the bootstrap (PVH module) or spawned by init; assumes the
//! easyfs+blk servers are up (ep50/51) so /bin/{gpu,input,compositor,client}
//! can be loaded. If a device is absent, that service is skipped.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

const FS_REQ: u64 = 50;
const FS_REP: u64 = 51;

// easyfs page layout (match easyfs_rs)
const FS_P_PATH: usize = 1024;
const FS_P_TOKEN: usize = 1280;
const FS_P_CHUNK: usize = 1288;
const FS_P_DATA: usize = 512;
const ELF_BASE: usize = 1536;

// virtio-mmio register offsets
const R_MAGIC: usize = 0x000;
const R_DEVID: usize = 0x008;
const VIRTIO_MAGIC: u32 = 0x7472_6976;

const DEV_GPU: u32 = 16;
const DEV_INPUT: u32 = 18;

const UP: u64 = 0xA001;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);

    let fs_slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
        Some(s) => s, None => { e::log(0xA0FF); e::exit(1) }
    };
    let mut fsp = match e::SharedPage::map(fs_slot, 4096) {
        Some(p) => p, None => { e::log(0xA0FF); e::exit(1) }
    };

    // 1) Discover: scan virtio-mmio slots 0..32, mint+map each, read DEVICE_ID.
    let mut gpu_slot: Option<u64> = None;
    let mut input_slots = [0u64; 8];
    let mut n_input = 0usize;
    let mut i = 0u64;
    while i < 32 {
        if let Some(dev) = e::platform_device(i) {
            if let Some(va) = e::device_map(dev) {
                // SAFETY: `va` is a mapped virtio-mmio device window; reading its
                // MagicValue register is a volatile MMIO load (side-effecting I/O).
                let magic = unsafe { core::ptr::read_volatile(va as *const u32) };
                if magic == VIRTIO_MAGIC {
                    // SAFETY: same mapped device window; DeviceID is a volatile MMIO read.
                    let id = unsafe { core::ptr::read_volatile((va + R_DEVID) as *const u32) };
                    if id == DEV_GPU && gpu_slot.is_none() { gpu_slot = Some(i); }
                    else if id == DEV_INPUT && n_input < 8 { input_slots[n_input] = i; n_input += 1; }
                }
            }
        }
        i += 1;
    }
    if gpu_slot.is_none() {
        e::log(0xA0F1); // no gpu -> no desktop
        e::exit(0);
    }

    // 2) Load the service ELFs from the VFS.
    let gpu = match load(&mut fsp, b"/bin/gpu") { Some(x) => x, None => { e::log(0xA0E1); e::exit(1) } };
    let comp = match load(&mut fsp, b"/bin/compositor") { Some(x) => x, None => { e::log(0xA0E2); e::exit(1) } };
    let client = match load(&mut fsp, b"/bin/client") { Some(x) => x, None => { e::log(0xA0E3); e::exit(1) } };

    // 3) Mint shared resources: fb region (1920x1080x4), display notif, input ring,
    //    input notif. create_shared_page / create_notification return cap slots.
    let fb_pages: u64 = (1920u64 * 1080 * 4 + 4095) / 4096;
    let fb_untyped = match e::untyped_create(fb_pages) { Some(u) => u, None => { e::log(0xA0E4); e::exit(1) } };
    let fb_region = match e::region_create_from_untyped(fb_untyped, 0, fb_pages) { Some(r) => r, None => { e::log(0xA0E4); e::exit(1) } };
    let disp_notif = match e::create_notification(0x0f) { Some(n) => n, None => { e::log(0xA0E5); e::exit(1) } };
    let input_ring = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(p) => p, None => { e::log(0xA0E6); e::exit(1) } };
    let input_notif = match e::create_notification(0x0f) { Some(n) => n, None => { e::log(0xA0E7); e::exit(1) } };

    // 4) GPU driver (persistent): device cap, queue page, fb region, disp notif.
    let gpu_t = match e::spawn(gpu) { Some(t) => t, None => { e::log(0xA0E8); e::exit(1) } };
    let gpu_q = match e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT) { Some(p) => p, None => { e::log(0xA0E9); e::exit(1) } };
    let gpu_dev = match e::platform_device(gpu_slot.unwrap()) { Some(d) => d, None => { e::log(0xA0EA); e::exit(1) } };
    let _ = e::cap_copy(gpu_dev, gpu_t, e::CAP_READ | e::CAP_WRITE);
    let _ = e::cap_copy(gpu_q, gpu_t, e::CAP_READ | e::CAP_WRITE);
    let _ = e::cap_copy(fb_region, gpu_t, e::CAP_READ | e::CAP_WRITE);
    let _ = e::cap_copy(disp_notif, gpu_t, e::CAP_RECV);

    // 5) Input drivers (persistent, one per input device).
    let mut nth = 0usize;
    while nth < n_input {
        let input = match load(&mut fsp, b"/bin/input") { Some(x) => x, None => break };
        let it = match e::spawn(input) { Some(t) => t, None => break };
        let q = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
        let ev = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
        let cfg = e::create_shared_page(e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT);
        let irq_notif = e::create_notification(0x0f);
        if let (Some(q), Some(ev), Some(cfg), Some(irq_notif)) = (q, ev, cfg, irq_notif) {
            // cfg[16] = this device's slot index in the shared input ring.
            if let Some(mut cfgp) = e::SharedPage::map(cfg, 4096) { e::wr_u64(cfgp.as_mut_slice(), 16, nth as u64); }
            let isl = input_slots[nth];
            if let Some(idev) = e::platform_device(isl) {
                let _ = e::cap_copy(idev, it, e::CAP_READ | e::CAP_WRITE);
            }
            let _ = e::cap_copy(q, it, e::CAP_READ | e::CAP_WRITE);
            let _ = e::cap_copy(ev, it, e::CAP_READ | e::CAP_WRITE);
            let _ = e::cap_copy(cfg, it, e::CAP_READ);
            let _ = e::cap_copy(input_ring, it, e::CAP_READ | e::CAP_WRITE);
            let _ = e::cap_copy(irq_notif, it, e::CAP_RECV);
            let _ = e::cap_copy(input_notif, it, e::CAP_SEND);
        }
        nth += 1;
    }

    // 6) Compositor (persistent): fb region, input ring, input notif(RECV),
    //    disp notif(SEND), client endpoint 100 (RECV).
    let comp_t = match e::spawn(comp) { Some(t) => t, None => { e::log(0xA0EB); e::exit(1) } };
    let _ = e::cap_copy(fb_region, comp_t, e::CAP_READ | e::CAP_WRITE);
    let _ = e::cap_copy(input_ring, comp_t, e::CAP_READ | e::CAP_WRITE);
    let _ = e::cap_copy(input_notif, comp_t, e::CAP_RECV);
    let _ = e::cap_copy(disp_notif, comp_t, e::CAP_SEND);
    // Client<->compositor endpoint: create ONE endpoint, grant the RECV cap to the
    // compositor and the SEND cap to the client. Both resolve it via find_endpoint()
    // (cap_objid) — capability-native, no hard-coded global id.
    let cli_ep = match e::create_endpoint(0x0f) { Some(x) => x, None => { e::log(0xA0EC); e::exit(1) } };
    let _ = e::cap_copy(cli_ep, comp_t, e::CAP_RECV);
    if let Some(cli_t) = e::spawn(client) {
        let _ = e::cap_copy(cli_ep, cli_t, e::CAP_SEND);
    }

    e::log(0xA0D0); // DESKTOP_UP
    // The desktop services are now resident and supervised by the scheduler. The
    // kernel marks the product system persistent at boot, so idle-blocked services
    // (waiting on IRQs/notifications) are a live desktop, not a deadlock. This
    // launcher's own job is done; park here so the spawned services keep running.
    loop { e::yield_now(); }
}

/// Load an ELF from the VFS into the fs page at ELF_BASE; returns a slice.
fn load(fsp: &mut e::SharedPage, path: &[u8]) -> Option<&'static [u8]> {
    e::wr_cstr(fsp.as_mut_slice(), FS_P_PATH, path);
    e::send(FS_REQ, 0u64.wrapping_sub(10));
    let rep = e::recv(FS_REP);
    let len = (rep >> 16) as usize;
    let tok = rep & 0xffff;
    if tok == 0 || len == 0 || len > (4096 - ELF_BASE) { return None; }
    let mut off = 0usize; let mut chunk = 0usize;
    while off < len {
        e::wr_u64(fsp.as_mut_slice(), FS_P_TOKEN, tok);
        e::wr_u64(fsp.as_mut_slice(), FS_P_CHUNK, chunk as u64);
        e::send(FS_REQ, 0u64.wrapping_sub(11));
        let got = e::recv(FS_REP) as usize;
        if got == 0 { break; }
        let cnt = core::cmp::min(got, len - off);
        // src page[P_DATA..] -> dst page[ELF_BASE..]; large chunks overlap, so
        // copy high->low (dst above src) to avoid clobbering unread bytes.
        let mut k = cnt;
        while k > 0 {
            k -= 1;
            let b = e::rd_u8(fsp.as_slice(), FS_P_DATA + k);
            e::wr_u8(fsp.as_mut_slice(), ELF_BASE + off + k, b);
        }
        off += cnt; chunk += (cnt + 511) / 512;
    }
    if off != len { return None; }
    // SAFETY: the entire image was just assembled at ELF_BASE within the mapped
    // shared page; the returned slice aliases that stable, process-lifetime page.
    Some(unsafe { core::slice::from_raw_parts(fsp.as_slice().as_ptr().add(ELF_BASE), len) })
}
