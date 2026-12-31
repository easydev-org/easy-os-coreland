//! easy-virtio — easyos platform glue for the external `virtio-core` crate.
//!
//! The virtio protocol logic (virtqueue, virtio-mmio v2 transport, device
//! state machines and wire protocols) is NOT reimplemented here: this crate
//! only implements the [`virtio_core::hal::HalTable`] platform abstraction for
//! an easyos ring-3 driver task.
//!
//! Startup capability convention (granted by init / the zone manager,
//! described in the startup page from `easy-svc::startup`):
//!
//!   * cap[0] — the device MMIO capability: either a 4 KiB Frame cap retyped
//!     by init from the seL4 device untyped covering the virtio-mmio window
//!     (selected by virtio DeviceID), or a device untyped (isDevice=1) from
//!     which the driver retypes one Frame. It is mapped read/write at
//!     [`MMIO_VA`]; the kernel maps device Frames with device attributes
//!     (PCD / Device-attr, NX). The matching 0x200-aligned virtio-mmio window
//!     inside the mapped page is located by magic/version/DeviceID.
//!   * cap[1] — a contiguous DMA arena Frame cap; mapped read/write at
//!     [`DMA_VA`], its physical base read with `Page_GetAddress`. All queues
//!     and data buffers are bump-allocated inside it.
//!   * cap[2] — request Endpoint cap.
//!   * cap[3] — Reply object cap for the server loop.
//!
//! A single device per server task, static state only.

#![no_std]
#![allow(unsafe_code)]

mod pci;

use core::sync::atomic::{AtomicU64, Ordering};
use easyrt as e;
use easy_svc::startup;
use virtio_core::hal::{DmaBuf, HalTable};
pub use virtio_core::pci::BarMap;
pub use pci::init_pci_caps;

/// Fixed VA where the driver maps its MMIO window. The x86 microvm host
/// bridge aperture is 0xfeb0_0000..0x100000000, which falls inside the
/// 2 MiB huge image mapping at 0x80_0000_0000 (IMAGE_BASE) on x86/aarch64;
/// map the device Frame in a free slot below the 1 GiB identity/PCI window
/// is not possible, so use the riscv-friendly high user VA that does not
/// collide with IMAGE_BASE..IMAGE_BASE+4MiB.
#[cfg(target_arch = "riscv64")]
pub const MMIO_VA: u64 = 0x2E_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
pub const MMIO_VA: u64 = 0x7F00_0000_0000;
/// Fixed VA where the DMA arena frame is mapped.
#[cfg(target_arch = "riscv64")]
pub const DMA_VA_FIXED: u64 = 0x3D_8000_0000;
#[cfg(not(target_arch = "riscv64"))]
pub const DMA_VA_FIXED: u64 = 0x7000_0000_0000;
/// Fixed VA where the PCI ECAM config-space page (1 MiB for bus 0) is mapped
/// when the PCI transport is used (issue: virtio-pci on q35).
#[cfg(target_arch = "riscv64")]
pub const ECAM_VA: u64 = 0x2F_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
pub const ECAM_VA: u64 = 0x7E00_0000_0000;
/// Fixed VA where a PCI BAR page is mapped (bar slot i at BAR_VA + i*0x10000).
#[cfg(target_arch = "riscv64")]
pub const BAR_VA: u64 = 0x2F_1000_0000;
#[cfg(not(target_arch = "riscv64"))]
pub const BAR_VA: u64 = 0x7E10_0000_0000;

static BARS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static PCI_MODE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Store the located PCI function's BarMap (see `virtio_core::pci::BarMap`).
pub fn store_bars(b: BarMap) {
    let mut buf = [0u64; 6];
    let mut i = 0usize; while i < 6 { buf[i] = b.bases[i] as u64; i += 1; }
    let ptr = BARS.swap(0, Ordering::Relaxed);
    let _ = ptr;
    let boxed = unsafe { &mut *(&raw mut BARS_STORAGE as *mut [u64; 6]) };
    *boxed = buf;
    BARS.store(boxed.as_ptr() as u64, Ordering::Relaxed);
}
static mut BARS_STORAGE: [u64; 6] = [0; 6];

/// The located PCI function's BarMap, or None when not in PCI mode.
pub fn bars() -> Option<BarMap> {
    let p = BARS.load(Ordering::Relaxed);
    if p == 0 { return None; }
    let a = unsafe { &*(p as *const [u64; 6]) };
    let mut m = BarMap::default();
    let mut i = 0usize; while i < 6 { m.bases[i] = a[i] as usize; i += 1; }
    Some(m)
}

pub fn set_pci_mode(v: bool) { PCI_MODE.store(v, Ordering::Relaxed); }
pub fn is_pci_mode() -> bool { PCI_MODE.load(Ordering::Relaxed) }

static MMIO_BASE: AtomicU64 = AtomicU64::new(0);
static DMA_VA: AtomicU64 = AtomicU64::new(0);
static DMA_PA: AtomicU64 = AtomicU64::new(0);
static DMA_LEN: AtomicU64 = AtomicU64::new(0);
static DMA_OFF: AtomicU64 = AtomicU64::new(0);
static DMA_FRAME: AtomicU64 = AtomicU64::new(0);
/// Frame cap slots of the DMA arena, in IOVA order (issue #18: handed to the
/// platform DMA-domain broker one by one).
static mut DMA_FRAMES: [u64; 2048] = [0; 2048];
/// Physically-contiguous chunks of the DMA arena: (VA offset, PA base, pages).
/// A DMA buffer must stay inside one chunk (device DMA is contiguous in PA).
static mut DMA_CHUNKS: [(u64, u64, u64); 8] = [(0, 0, 0); 8];
const DMA_FRAMES_MAX: usize = 2048;
const DMA_CHUNKS_MAX: usize = 8;
static mut DMA_NCHUNKS: usize = 0;
/// DMA domain (issue #18): PCI requester id of this device when a DMA domain
/// was brokered by `platform` (0 = no IOMMU: direct physical DMA).
static DMA_RID: AtomicU64 = AtomicU64::new(0);

/// Locate the virtio-mmio window with device id `did` inside the mapped page
/// at `page_va` (the 4 KiB Frame covers one or more 0x200-spaced windows).
unsafe fn find_window(page_va: u64, did: u32) -> u64 {
    let p = page_va as *const u32;
    let mut off = 0u64;
    while off < 0x1000 {
        let w = p.add((off / 4) as usize);
        if core::ptr::read_volatile(w) == 0x7472_6976
            && core::ptr::read_volatile(w.add(1)) >= 2
            && core::ptr::read_volatile(w.add(2)) == did
        {
            return page_va + off;
        }
        off += 0x200;
    }
    0
}

/// Initialise the platform glue from the startup capabilities for the virtio
/// device `did` (virtio DeviceID: 1 net, 2 blk, 3 console, 4 rng, 5 balloon,
/// 8 scsi, 9 p9, 16 gpu, 18 input, 19 vsock, 25 snd). Returns the MMIO window
/// VA, or 0 when no matching window was granted.
pub unsafe fn init(did: u32) -> u64 {
    let cap0 = startup::cap_slot(0).unwrap_or(0);
    let cap1 = startup::cap_slot(1).unwrap_or(0);
    // cap[0] is the IF_PLATFORM endpoint (kind 22): the platform service owns
    // the device inventory and returns the MMIO Frame cap for our DeviceID.
    // Fall back to the legacy direct device cap/frame when cap[0] is not an
    // endpoint.
    if cap0 != 0 && e::debug_cap_identify(cap0) == 4 {
        if let Some(frame) = platform_device_frame(cap0, did) {
            // virtio-mmio transport: pass the DMA arena as cap1 (the untyped
            // or 2 MiB Frame granted at startup slot 1).
            return init_caps(frame, cap1, did);
        }
        // No virtio-mmio device of this type: try the PCI transport
        // (q35/i440fx has no virtio-mmio; virtio-pci devices are found via
        // the ECAM config-space page granted by init at startup cap slot 4).
        MMIO_BASE.store(0, Ordering::Relaxed);
        if pci::init_pci_from_caps(cap1, did) { return MMIO_BASE.load(Ordering::Relaxed); }
        return 0;
    }
    init_caps(cap0, cap1, did)
}

/// Ask the `platform` service (endpoint cap `ep`) for the MMIO Frame of the
/// virtio device `did` (`IF_PLATFORM OP_DEVICE_BY_ID = 2`). The reply carries
/// the Frame cap into our receive slot (`easy_svc::ipc::RECV_SLOT`); the cap
/// stays there for the task lifetime (it backs the MMIO mapping).
unsafe fn platform_device_frame(ep: u64, did: u32) -> Option<u64> {
    e::ipc_set_receive_slot(e::SELF_CNODE, easy_svc::ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
    let info = e::mi_new(2, 0, 0, 1);
    e::call(ep, info, &[did as u64], &[]);
    let mut rep = [0u64; 4];
    let (ri, _) = e::ipc_get_msg(&mut rep);
    let word = rep[0];
    let err = if word & (1u64 << 63) != 0 { true } else { false };
    let _ = ri;
    if err { return None; }
    let rslot = easy_svc::ipc::RECV_SLOT;
    if e::debug_cap_identify(rslot) != 1 { return None; }
    // Move the Frame cap out of the reserved receive slot into a fresh slot:
    // RECV_SLOT is reused by session::serve for every incoming capability
    // transfer, and leaving the MMIO Frame there would corrupt both the
    // device mapping and later transfers.
    let slot = easy_svc::caps::alloc_slot();
    let rights = e::CAP_READ | e::CAP_WRITE | e::CAP_GRANT;
    if e::cnode_copy(slot, e::ROOT_DEPTH as u64, e::SELF_CNODE, rslot,
                     e::ROOT_DEPTH as u64, rights, e::SELF_CNODE).is_err() {
        return None;
    }
    let _ = e::cnode_delete(rslot, e::ROOT_DEPTH as u64);
    Some(slot)
}

/// Initialise the platform glue from explicit device / DMA capability slots
/// (used by the root task `init`, which drives virtio-blk directly before the
/// driver services exist).
/// `platform` endpoint ops used by the DMA-domain client (issue #18).
const OP_DEVICE_RID: u64 = 18;
const OP_DOMAIN_INFO: u64 = 13;
const OP_DOMAIN_CREATE: u64 = 14;
const OP_DOMAIN_MAP: u64 = 15;

/// Call `platform` (endpoint cap `ep`) with `op`/`words` and no extra caps.
/// Returns the reply value, or None on an error reply.
unsafe fn platform_call(ep: u64, op: u64, words: &[u64]) -> Option<u64> {
    let info = e::mi_new(op, 0, 0, words.len() as u64);
    e::call(ep, info, words, &[]);
    let mut rep = [0u64; 4];
    let _ = e::ipc_get_msg(&mut rep);
    if rep[0] & (1u64 << 63) != 0 { None } else { Some(rep[0]) }
}

/// Call `platform` with one extra Frame cap transferred (OP_DOMAIN_MAP).
unsafe fn platform_call_cap(ep: u64, op: u64, words: &[u64], cap: u64) -> bool {
    e::ipc_set_receive_slot(e::SELF_CNODE, easy_svc::ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
    let info = e::mi_new(op, 0, 1, words.len() as u64);
    let _ = e::call(ep, info, words, &[cap]);
    let mut rep = [0u64; 4];
    let _ = e::ipc_get_msg(&mut rep);
    // On success `platform` moved the received Frame cap out of RECV_SLOT
    // into its own persistent slot (serve would otherwise release it). On an
    // error reply the kernel may still have installed the caller's copy in
    // RECV_SLOT: release it so the next transfer finds the slot empty.
    let rs = easy_svc::ipc::RECV_SLOT;
    if rep[0] & (1u64 << 63) != 0 {
        if e::debug_cap_identify(rs) != 0 {
            if e::debug_cap_identify(rs) == 1 { let _ = e::frame_unmap(rs); }
            let _ = e::cnode_delete(rs, e::ROOT_DEPTH as u64);
        }
        return false;
    }
    let _ = rs;
    true
}

/// Retype 4 KiB Frames of a RAM untyped into fresh slots of our root CNode
/// (one `Untyped_Retype` per page; a failed retype means the untyped is
/// full). The retyped slots are written to `out`; returns the count.
unsafe fn retype_frames(ut: u64, out: &mut [u64]) -> usize {
    #[cfg(target_arch = "x86_64")]
    let ty = e::OT_X86_4K;
    #[cfg(target_arch = "aarch64")]
    let ty = e::OT_ARM_SMALL_PAGE;
    #[cfg(target_arch = "riscv64")]
    let ty = e::OT_RISCV_4K_PAGE;
    let mut n = 0usize;
    while n < out.len() {
        let slot = easy_svc::caps::alloc_slot();
        match e::untyped_retype(ut, ty, 12, e::SELF_CNODE, 0, 0, slot, 1) {
            Ok(()) => { out[n] = slot; n += 1; }
            Err(_) => break,
        }
    }
    n
}



/// Issue #18: DMA arena from RAM untyped(s): retype 4 KiB Frames, map them at
/// DMA_VA_FIXED and — when an IOMMU is present — hand each Frame to the
/// `platform` DMA-domain broker. Shared by the virtio-mmio and virtio-pci
/// transports. Returns true when the arena is usable.
pub unsafe fn init_dma(cap1: u64, did: u32, plat_ep: u64) -> bool {
        // Issue #18: the DMA arena is granted as RAM untyped(s). Retype their
        // 4 KiB Frames into our CNode, map them contiguously at DMA_VA_FIXED,
        // and — when an IOMMU is present — hand each Frame cap to the
        // `platform` DMA-domain broker (seL4 X86_Page_Map_IO, identity IOVA ==
        // frame PA). Without an IOMMU (OP_DOMAIN_INFO == 0) the frames are
        // used directly by physical address (existing behaviour).
        easy_svc::caps::ensure_leaf_tables(e::SELF_VSPACE, DMA_VA_FIXED);
        let mut uts = [0u64; 8];
        let mut nut = 0usize;
        uts[nut] = cap1; nut += 1;
        for i in 4..12u64 {
            let c = match startup::cap_slot(i as usize) { Some(v) => v, None => break };
            if c == 0 || e::debug_cap_identify(c) != 2 { break; }
            if nut < uts.len() { uts[nut] = c; nut += 1; }
        }
        // Pre-create the leaf page tables for the whole DMA VA window range
        // (up to 4 x 2 MiB = 16 MiB) BEFORE retyping frames: the page tables
        // come from the same untyped, and they must not sit in the middle of
        // the frame run, otherwise the arena's physical addresses would not
        // be contiguous across 2 MiB window boundaries.
        for w in 0..4u64 {
            easy_svc::caps::ensure_leaf_tables(e::SELF_VSPACE, DMA_VA_FIXED + w * 0x20_0000);
        }
        let mut pages = 0u64;
        for k in 0..nut {
            let mut slots = [0u64; 2048];
            let n = retype_frames(uts[k], &mut slots);
            if n == 0 { break; }
            let va_base = DMA_VA_FIXED + pages * 4096;
            let mut nmap = 0usize;
            for i in 0..n {
                if easy_svc::caps::frame_map(slots[i], e::SELF_VSPACE,
                    va_base + (i as u64) * 4096, e::CAP_READ_WRITE, 0).is_err() { break; }
                nmap += 1;
            }
            if nmap == 0 { break; }
            let cpa = match e::frame_get_address(slots[0]) { Ok(v) => v, Err(_) => break };
            let nc = DMA_NCHUNKS;
            if nc < DMA_CHUNKS_MAX {
                DMA_CHUNKS[nc] = (pages, cpa, nmap as u64);
                DMA_NCHUNKS = nc + 1;
            }
            for i in 0..nmap {
                let pi = (pages as usize) + i;
                if pi < DMA_FRAMES_MAX { DMA_FRAMES[pi] = slots[i]; }
            }
            pages += nmap as u64;
        }
        if pages == 0 { e::console_write(b"[virtio] dma untyped empty\n"); return false; }
        // Physical base of the first chunk (frames are contiguous within each
        // untyped; the device-visible addresses are frame PAs).
        let pa0 = match e::frame_get_address(DMA_FRAMES[0]) { Ok(v) => v, Err(_) => return false };
        if plat_ep != 0 {
            if let Some(info) = platform_call(plat_ep, OP_DOMAIN_INFO, &[]) {
                if info != 0 {
                    // The PCI requester id comes from init's env
                    // VIRTIO_PCI_RID=<dec> (virtio-pci transport); fall back
                    // to platform OP_DEVICE_RID (ECAM scan) for the mmio path.
                    let rid = {
                        let mut rid = None;
                        for ei in 0..16 {
                            let mut buf = [0u8; 64];
                            let n = startup::env(ei, &mut buf);
                            if n == 0 { break; }
                            if let Some(rest) = buf[..n].strip_prefix(b"VIRTIO_PCI_RID=") {
                                let mut v = 0u64;
                                for &c in rest { if c.is_ascii_digit() { v = v * 10 + (c - b'0') as u64; } }
                                rid = Some(v);
                                break;
                            }
                        }
                        rid.or_else(|| platform_call(plat_ep, OP_DEVICE_RID, &[did as u64]))
                    };
                    if let Some(rid) = rid {
                        let domain = 1u64 + (did as u64 & 7);
                        if platform_call(plat_ep, OP_DOMAIN_CREATE, &[rid, domain]).is_some() {
                            let count = core::cmp::min(pages as usize, DMA_FRAMES_MAX);
                            for i in 0..count {
                                let iova = match e::frame_get_address(DMA_FRAMES[i]) { Ok(v) => v, Err(_) => break };
                                let rights = e::CAP_READ | e::CAP_WRITE;
                                if !platform_call_cap(plat_ep, OP_DOMAIN_MAP,
                                    &[rid, iova, rights], DMA_FRAMES[i]) { break; }
                            }
                            DMA_RID.store(rid & 0xffff, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
        DMA_VA.store(DMA_VA_FIXED, Ordering::Relaxed);
        DMA_PA.store(pa0, Ordering::Relaxed);
        DMA_LEN.store(pages * 4096, Ordering::Relaxed);
        DMA_OFF.store(0, Ordering::Relaxed);
        DMA_FRAME.store(DMA_FRAMES[0], Ordering::Relaxed);
    true
}

/// Root-task DMA init: `dma_cap` is a 2 MiB Frame (init's direct-disk path).
pub unsafe fn init_dma_root(dma_cap: u64) -> bool {
    if dma_cap == 0 { return false; }
    let va = DMA_VA_FIXED;
    let pa = e::frame_get_address(dma_cap).unwrap_or(0);
    let total = 2u64 << 20;
    if easy_svc::caps::frame_map(dma_cap, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
        let cap2 = easy_svc::caps::alloc_slot();
        let _ = e::cnode_copy(cap2, e::ROOT_DEPTH as u64, e::SELF_CNODE, dma_cap,
                              e::ROOT_DEPTH as u64, e::CAP_READ, e::SELF_CNODE);
        let _ = easy_svc::caps::frame_map(cap2, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0);
    }
    if pa != 0 {
        DMA_CHUNKS[0] = (0, pa, total / 4096);
        DMA_NCHUNKS = 1;
    }
    DMA_VA.store(va, Ordering::Relaxed);
    DMA_PA.store(pa, Ordering::Relaxed);
    DMA_LEN.store(total, Ordering::Relaxed);
    DMA_OFF.store(0, Ordering::Relaxed);
    DMA_FRAME.store(dma_cap, Ordering::Relaxed);
    pa != 0
}

pub unsafe fn init_caps(cap0: u64, cap1: u64, did: u32) -> u64 {
    let mut page_va = 0u64;
    if cap0 != 0 {
        match e::debug_cap_identify(cap0) {
            // 2 = untyped_cap (device untyped): retype one Frame and Page_Map it.
            2 => {
                if let Ok(frame) = easy_svc::caps::create_frame_from(cap0) {
                    if easy_svc::caps::frame_map(frame, e::SELF_VSPACE, MMIO_VA, e::CAP_READ_WRITE, 0).is_ok() {
                        page_va = MMIO_VA;
                    }
                }
            }
            // 1 = frame_cap (retyped from the device untyped by init).
            1 => {
                // Device Frame: aarch64 VMAttributes Cacheable=bit0 must be
                // clear so the leaf is mapped Device-nGnRnE (easyrt::frame_map
                // rewrites 0 to the normal-memory default 3); pass 2 (Parity
                // only). Other arches use 0.
                #[cfg(target_arch = "aarch64")]
                let attrs = 2u64;
                #[cfg(not(target_arch = "aarch64"))]
                let attrs = 0u64;
                if easy_svc::caps::frame_map(cap0, e::SELF_VSPACE, MMIO_VA, e::CAP_READ_WRITE, attrs).is_ok() {
                    page_va = MMIO_VA;
                }
            }
            // Any other non-zero value is treated as a ready-mapped VA.
            _ => page_va = cap0,
        }
    }
    let mmio_va = if page_va != 0 { find_window(page_va, did) } else { 0 };


    MMIO_BASE.store(mmio_va, Ordering::Relaxed);
    // Issue #18: DMA arena from RAM untyped(s): retype their 4 KiB Frames up
    // front (they are physically contiguous: free index 0.. in the untyped),
    // map them into our VSpace, and when an IOMMU is present ask `platform`
    // to map every frame into the device's DMA domain (seL4 X86_Page_Map_IO,
    // identity IOVA == frame PA). Without an IOMMU the frames are used
    // directly by physical address (existing behaviour).
    //
    // Page tables for our VSpace are carved from the same untyped (create()
    // uses the BootInfo untyped), so allocate the leaf page tables FIRST and
    // only then retype the remaining pages as DMA Frames.
    if cap1 != 0 && e::debug_cap_identify(cap1) == 2 {
        let pe = if cap0 != 0 && e::debug_cap_identify(cap0) == 4 { cap0 } else { 0 };
        if !init_dma(cap1, did, pe) { return 0; }
    } else if cap1 != 0 {
        // Legacy path (root task init / direct-driver glue): a 2 MiB DMA Frame
        // cap (plus optional physically contiguous follow-on Frames).
        let va = DMA_VA_FIXED;
        // NOTE: frame_map() creates missing leaf page tables itself (from the
        // caller's BootInfo untyped); do NOT pre-create them from the DMA
        // untyped here (that is only needed in the untyped-DMA branch above,
        // where the BootInfo untyped IS the DMA untyped).
        let pa = e::frame_get_address(cap1).unwrap_or(0);
        let mut total = 2u64 << 20;
        if easy_svc::caps::frame_map(cap1, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
            // The root task's direct-disk path: the DMA frame may already be
            // mapped/reset; map a derived copy at the same VA.
            let cap2 = easy_svc::caps::alloc_slot();
            let _ = e::cnode_copy(cap2, e::ROOT_DEPTH as u64, e::SELF_CNODE, cap1,
                                  e::ROOT_DEPTH as u64, e::CAP_READ, e::SELF_CNODE);
            let _ = easy_svc::caps::frame_map(cap2, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0);
        }
        if pa != 0 {
            let mut last_pa = pa;
            for i in 4..8u64 {
                let c = match startup::cap_slot(i as usize) { Some(v) => v, None => break };
                if c == 0 || e::debug_cap_identify(c) != 1 { break; }
                let next_pa = match e::frame_get_address(c) { Ok(v) => v, Err(_) => break };
                if next_pa != last_pa + (2 << 20) { break; }
                let next_va = va + total;
                if easy_svc::caps::frame_map(c, e::SELF_VSPACE, next_va, e::CAP_READ_WRITE, 0).is_err() {
                    break;
                }
                total += 2 << 20;
                last_pa = next_pa;
            }
        }
        // One contiguous chunk for the legacy 2 MiB Frame arena (+ contiguous
        // follow-on Frames merged above): device DMA addresses are linear.
        if pa != 0 {
            DMA_CHUNKS[0] = (0, pa, total / 4096);
            DMA_NCHUNKS = 1;
        }
        DMA_VA.store(va, Ordering::Relaxed);
        DMA_PA.store(pa, Ordering::Relaxed);
        DMA_LEN.store(total, Ordering::Relaxed);
        DMA_OFF.store(0, Ordering::Relaxed);
        DMA_FRAME.store(cap1, Ordering::Relaxed);
    }
    mmio_va
}

pub unsafe fn mmio_base() -> u64 { MMIO_BASE.load(Ordering::Relaxed) }

/// Reset the DMA bump allocator after the device was re-initialised (the old
/// virtqueues are abandoned once the device is reset, so their frames are free
/// again). Only the root task's direct-disk path uses this.
pub unsafe fn reset_dma() {
    if DMA_VA.load(Ordering::Relaxed) != 0 { DMA_OFF.store(0, Ordering::Relaxed); }
}

/// Allocate a DMA buffer from the bump arena. `align` must be a power of two.
pub unsafe fn dma_alloc(len: usize, align: usize) -> Option<DmaBuf> {
    let va = DMA_VA.load(Ordering::Relaxed);
    let pa = DMA_PA.load(Ordering::Relaxed);
    let cap = DMA_LEN.load(Ordering::Relaxed);
    if va == 0 || pa == 0 || cap == 0 { return None; }
    let align = (align as u64).max(1);
    let cur = DMA_OFF.load(Ordering::Relaxed);
    let start = (cur + align - 1) & !(align - 1);
    let end = start.checked_add(len as u64)?;
    if end > cap { return None; }
    // Device-visible address: must stay inside one physically-contiguous
    // chunk of the arena (device DMA addresses are linear).
    let mut dma = None;
    for ci in 0..DMA_NCHUNKS {
        let (va_off, cpa, cpages) = DMA_CHUNKS[ci];
        let cend = va_off + cpages * 4096;
        if start >= va_off && end <= cend {
            dma = Some(cpa + (start - va_off));
            break;
        }
    }
    let dma = dma?;

    DMA_OFF.store(end, Ordering::Relaxed);
    Some(DmaBuf { virt: (va + start) as *mut u8, dma, len })
}

pub unsafe fn dma_free(_b: DmaBuf) {}

#[inline] unsafe fn r8(a: usize) -> u8 { core::ptr::read_volatile(a as *const u8) }
#[inline] unsafe fn w8(a: usize, v: u8) { core::ptr::write_volatile(a as *mut u8, v) }
#[inline] unsafe fn r16(a: usize) -> u16 { core::ptr::read_volatile(a as *const u16) }
#[inline] unsafe fn w16(a: usize, v: u16) { core::ptr::write_volatile(a as *mut u16, v) }
#[inline] unsafe fn r32(a: usize) -> u32 { core::ptr::read_volatile(a as *const u32) }
#[inline] unsafe fn w32(a: usize, v: u32) { core::ptr::write_volatile(a as *mut u32, v) }

unsafe extern "C" fn h_r8(_: *mut core::ffi::c_void, a: usize) -> u8 { r8(a) }
unsafe extern "C" fn h_w8(_: *mut core::ffi::c_void, a: usize, v: u8) { w8(a, v) }
unsafe extern "C" fn h_r16(_: *mut core::ffi::c_void, a: usize) -> u16 { r16(a) }
unsafe extern "C" fn h_w16(_: *mut core::ffi::c_void, a: usize, v: u16) { w16(a, v) }
unsafe extern "C" fn h_r32(_: *mut core::ffi::c_void, a: usize) -> u32 { r32(a) }
unsafe extern "C" fn h_w32(_: *mut core::ffi::c_void, a: usize, v: u32) { w32(a, v) }
unsafe extern "C" fn h_pci_r(_: *mut core::ffi::c_void, o: u16, l: u8) -> u32 {
    pci::pci_read(o, l)
}
unsafe extern "C" fn h_pci_w(_: *mut core::ffi::c_void, o: u16, l: u8, v: u32) {
    pci::pci_write(o, l, v);
}
unsafe extern "C" fn h_dma_alloc(_: *mut core::ffi::c_void, len: usize, align: usize, out: *mut DmaBuf) -> bool {
    match dma_alloc(len, align) { Some(b) => { *out = b; true }, None => false }
}
unsafe extern "C" fn h_dma_free(_: *mut core::ffi::c_void, b: *const DmaBuf) { dma_free(*b); }
unsafe extern "C" fn h_sync(_: *mut core::ffi::c_void, _b: *const DmaBuf) {}

/// Monotonic microseconds. D (seL4-style): user space reads the hardware
/// counter directly and converts with the platform frequency (`easyrt::clock`);
/// there is no kernel clock page.
extern "C" fn h_now_us(_: *mut core::ffi::c_void) -> u64 {
    easyrt::clock::now_us()
}
extern "C" fn h_delay_us(_: *mut core::ffi::c_void, us: u32) {
    let start = h_now_us(core::ptr::null_mut());
    while h_now_us(core::ptr::null_mut()) < start + us as u64 { core::hint::spin_loop(); }
}
extern "C" fn h_page_size(_: *mut core::ffi::c_void) -> usize { 4096 }
extern "C" fn h_log(_: *mut core::ffi::c_void, _level: u8, msg: *const u8, len: usize) {
    let s = unsafe { core::slice::from_raw_parts(msg, len) };
    easyrt::console_write(s);
    easyrt::console_write(b"\n");
}

static mut HAL_INNER: HalTable = HalTable {
    ctx: core::ptr::null_mut(),
    mmio_read8: h_r8, mmio_write8: h_w8,
    mmio_read16: h_r16, mmio_write16: h_w16,
    mmio_read32: h_r32, mmio_write32: h_w32,
    pci_read_config: h_pci_r, pci_write_config: h_pci_w,
    dma_alloc: h_dma_alloc, dma_free: h_dma_free,
    dma_sync_for_device: h_sync, dma_sync_for_cpu: h_sync,
    now_us: h_now_us, delay_us: h_delay_us,
    page_size: h_page_size, log: h_log,
};

/// `HalTable` pointer expected by virtio-core device drivers.
pub fn hal() -> *const HalTable { &raw const HAL_INNER }

/// Standard server `(request_ep, reply_obj)` caps from the startup page.
pub fn server_caps() -> Option<(u64, u64)> {
    let ep = startup::cap_slot(2)?;
    let rep = startup::cap_slot(3)?;
    if ep == 0 || rep == 0 { return None; }
    Some((ep, rep))
}


/// A virtio-blk device driven directly through `virtio-core` and exposed as
/// an `easy_svc::store::BlockDev` (512-byte blocks). Used by `init` (to read
/// the boot manifest and service ELF images from the disk) and by `store`
/// (which owns the disk after boot).
pub struct VirtioBlk {
    pub blocks: usize,
}

impl VirtioBlk {
    /// Bring up virtio-blk on an already initialised `easy_virtio` device.
    pub unsafe fn from_inited() -> Option<VirtioBlk> {
        let cap = virtio_core::blk_dev::virtio_blk_capacity();
        if cap == 0 { return None; }
        let bs = virtio_core::blk_dev::virtio_blk_block_size() as u64;
        let blocks = cap * 512 / if bs == 0 { 512 } else { bs };
        Some(VirtioBlk { blocks: blocks as usize })
    }

    /// Read `len` bytes starting at 512-byte `sector` into `buf`.
    ///
    /// The whole slice is submitted to `virtio-core` in one call: it splits
    /// internally at its DMA buffer size (`MAX_IO_CHUNK = 32 KiB` in the
    /// external virtio-core crate), so there is no reason to pre-slice here
    /// (issue #24).
    pub unsafe fn read_at(&self, sector: u64, buf: &mut [u8]) -> bool {
        if buf.is_empty() { return true; }
        let r = virtio_core::blk_dev::virtio_blk_read(sector, buf.as_mut_ptr(), buf.len());
        r == buf.len() as i32
    }

    /// Write `len` bytes starting at 512-byte `sector` from `buf`.
    pub unsafe fn write_at(&self, sector: u64, buf: &[u8]) -> bool {
        if buf.is_empty() { return true; }
        let r = virtio_core::blk_dev::virtio_blk_write(sector, buf.as_ptr(), buf.len());
        r == buf.len() as i32
    }
}

impl easy_svc::store::BlockDev for VirtioBlk {
    fn blocks(&self) -> usize { self.blocks }
    fn read(&mut self, blk: usize, out: &mut [u8; 512]) -> bool {
        if blk >= self.blocks { return false; }
        unsafe { self.read_at(blk as u64, out) }
    }
    fn write(&mut self, blk: usize, data: &[u8; 512]) -> bool {
        if blk >= self.blocks { return false; }
        unsafe { self.write_at(blk as u64, data) }
    }
    fn read_bulk(&mut self, blk: usize, out: &mut [u8]) -> bool {
        if blk + out.len() / 512 > self.blocks { return false; }
        unsafe { self.read_at(blk as u64, out) }
    }
    fn write_bulk(&mut self, blk: usize, data: &[u8]) -> bool {
        if blk + data.len() / 512 > self.blocks { return false; }
        unsafe { self.write_at(blk as u64, data) }
    }
    fn flush(&mut self) {
        unsafe { let _ = virtio_core::blk_dev::virtio_blk_flush(); }
    }
}
