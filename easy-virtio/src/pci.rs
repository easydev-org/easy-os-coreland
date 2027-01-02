//! virtio-pci (modern 1.0+) transport glue for easyos (q35 / i440fx).
//!
//! virtio-core's `pci.rs` implements the protocol (vendor capability parsing,
//! common/notify/ISR structures, `VirtioPci::probe`, `BarMap`). This module
//! only supplies the platform pieces:
//!
//!   * `cap[4]` — the PCI ECAM config-space page (4 KiB Frame, one page per
//!     PCI function: ECAM offset (dev<<15 | fn<<12)) mapped read/write at
//!     [`ECAM_VA`]. All `pci_read_config` / `pci_write_config` accesses of
//!     the located function go through this page (config offset 0..0xfff maps
//!     directly).
//!   * `cap[5..]` — one 4 KiB Frame per page of every memory BAR of the
//!     function (BAR order, pages ascending). Each BAR's pages are mapped at
//!     [`BAR_VA`] + bar*0x10000 + page*0x1000 and handed to virtio-core as a
//!     `BarMap`.
//!
//! `init_pci(did)` maps these and fills the BarMap; the driver then calls the
//! device-specific `virtio_*_init_pci(hal, &bars)` instead of the mmio
//! `virtio_*_init(hal, base)`.

use core::sync::atomic::Ordering;
use easyrt as e;
use easy_svc::startup;

use crate::{BarMap, ECAM_VA, BAR_VA};

#[allow(dead_code)]
const CFG_VENDOR: u16 = 0x00;
const CFG_BAR0: u16 = 0x10;

static ECAM_BASE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Frame cap slots of the mapped BAR pages, in the order init granted them
/// (ECAM cap 4, then BAR pages 5..). Used by virtio-gpud to hand the hostmem
/// BAR4 pages to clients for zero-copy blob access.
static mut BAR_FRAMES: [u64; 128] = [0; 128];
static mut BAR_FRAME_N: usize = 0;

/// Frame cap slots of the mapped BAR pages, in BAR order.
pub fn bar_frames() -> &'static [u64] {
    let n = unsafe { BAR_FRAME_N };
    if n == 0 { return &[]; }
    unsafe { core::slice::from_raw_parts(core::ptr::addr_of!(BAR_FRAMES) as *const u64, n) }
}
/// Index of the first page of BAR `bar` in [`bar_frames`] and its page count.
pub fn bar_frame_range(bar: u8) -> (usize, usize) {
    unsafe {
        let n = BAR_FRAME_N;
        let mut idx = 0usize;
        for i in 0..bar as usize { idx += BAR_PAGES[i] as usize; }
        if idx >= n { return (0, 0); }
        let cnt = (BAR_PAGES[bar as usize] as usize).min(n - idx);
        (idx, cnt)
    }
}
static mut BAR_PAGES: [u8; 6] = [0; 6];

#[inline]
fn ecam_base() -> u64 { ECAM_BASE.load(Ordering::Relaxed) }

/// Read `len` (1/2/4) bytes at config offset `off` of the located function.
pub unsafe fn pci_read(off: u16, len: u8) -> u32 {
    let p = (ecam_base() + off as u64) as *const u8;
    match len {
        1 => core::ptr::read_volatile(p) as u32,
        2 => core::ptr::read_volatile(p as *const u16) as u32,
        _ => core::ptr::read_volatile(p as *const u32),
    }
}

/// Write `len` (1/2/4) bytes at config offset `off`.
pub unsafe fn pci_write(off: u16, len: u8, v: u32) {
    let p = (ecam_base() + off as u64) as *mut u8;
    match len {
        1 => core::ptr::write_volatile(p, v as u8),
        2 => core::ptr::write_volatile(p as *mut u16, v as u16),
        _ => core::ptr::write_volatile(p as *mut u32, v),
    }
}

/// Place an unassigned memory BAR (firmware-less boot, P2.9): standard
/// all-ones sizing probe, then write a free base in the PCI hole
/// (0xf100_0000 + bar*0x4000, aligned to the BAR size). Returns the base or 0.
unsafe fn bar_assign(bar_off: u16, bar_idx: u8) -> u64 {
    let raw = pci_read(bar_off, 4);
    if raw & 1 != 0 { return 0; } // I/O BAR
    let orig_hi = if (raw >> 1) & 0x3 == 2 { pci_read(bar_off + 4, 4) } else { 0 };
    pci_write(bar_off, 4, 0xffff_ffff);
    let sz = pci_read(bar_off, 4) & !0xf;
    pci_write(bar_off, 4, raw);
    if sz == 0 || sz == 0xffff_ffff { return 0; }
    let size = (!sz as u64) + 1;
    if size > (1u64 << 30) { return 0; }
    let base = (0xf100_0000u64 + (bar_idx as u64) * 0x4000) & !(size.max(0x1000) - 1);
    pci_write(bar_off, 4, base as u32);
    if (raw >> 1) & 0x3 == 2 {
        pci_write(bar_off + 4, 4, 0);
    } else { let _ = orig_hi; }
    base
}

/// Size of the memory BAR at `bar_off` in bytes (by the standard all-ones
/// probe; returns 0 for an I/O or empty BAR).
unsafe fn bar_size(bar_off: u16) -> u64 {
    let raw = pci_read(bar_off, 4);
    if raw & 1 != 0 { return 0; }
    let orig = raw;
    pci_write(bar_off, 4, 0xffff_ffff);
    let sz = pci_read(bar_off, 4) & !0xf;
    pci_write(bar_off, 4, orig);
    if sz == 0 { 0 } else { (!sz as u64) + 1 }
}

/// Enable memory space + bus master in the PCI command register.
#[allow(dead_code)]
unsafe fn enable_device() {
    let cmd = pci_read(0x04, 2);
    pci_write(0x04, 2, (cmd & 0xffff) | 0x6);
}

/// Map the granted ECAM function page (4 KiB, startup `cap[4]`) and the BAR
/// page Frames (startup `cap[5..]`), fill the BarMap and enable the device.
/// The ECAM cap IS this function's config page (config offset 0..0xfff maps
/// directly at ECAM_VA), so no scan is needed.
unsafe fn map_transport(ecam_cap: u64, bar_caps: &[u64], _did: u32) -> Option<BarMap> {
    if ecam_cap == 0 || e::debug_cap_identify(ecam_cap) != 1 { return None; }
    if easy_svc::caps::frame_map(ecam_cap, e::SELF_VSPACE, ECAM_VA, e::CAP_READ_WRITE, 0).is_err() {
        return None;
    }
    ECAM_BASE.store(ECAM_VA, Ordering::Relaxed);
    // Enable memory space + bus master on the function.
    let cmd = pci_read(0x04, 2);
    pci_write(0x04, 2, (cmd & 0xffff) | 0x6);
    // Walk the memory BARs; consume the granted frames in BAR order.
    let mut bars = BarMap::default();
    let mut next = 0usize;
    let mut i = 0u8;
    // Record BAR page Frame cap slots (flat order) for zero-copy handoff.
    unsafe {
        BAR_FRAME_N = 0;
        BAR_PAGES = [0; 6];
    }
    let mut bar_frame_idx = [0usize; 6];
    while i < 6 {
        let off = CFG_BAR0 + (i as u16) * 4;
        let raw = pci_read(off, 4);
        if raw & 1 != 0 { i += 1; continue; } // I/O BAR
        let is64 = (raw >> 1) & 0x3 == 2;
        // Firmware may have left the BAR unassigned (base 0): place it now
        // and write the base back (P2.9). Reads of the bar base happen in
        // virtio-core via the capability offsets, not the BAR base, so only
        // the frame mapping at BAR_VA depends on our base_va.
        let cur = pci_read(off, 4) & !0xf;
        if cur == 0 { let _ = bar_assign(off, i); }
        let size = bar_size(off);
        if size == 0 { i += if is64 { 2 } else { 1 }; continue; }
        let pages = core::cmp::min(16u64, core::cmp::max(1u64, size / 0x1000));
        let base_va = BAR_VA + (i as u64) * 0x10000;
        let mut mapped = 0u64;
        bar_frame_idx[i as usize] = unsafe { BAR_FRAME_N };
        while mapped < pages && next < bar_caps.len() {
            let cap = bar_caps[next];
            next += 1;
            if cap == 0 || e::debug_cap_identify(cap) != 1 { break; }
            if easy_svc::caps::frame_map(cap, e::SELF_VSPACE,
                base_va + mapped * 0x1000, e::CAP_READ_WRITE, 0).is_err() { break; }
            unsafe {
                if BAR_FRAME_N < 128 {
                    let p = core::ptr::addr_of_mut!(BAR_FRAMES) as *mut u64;
                    *p.add(BAR_FRAME_N) = cap;
                    BAR_FRAME_N += 1;
                }
            }
            mapped += 1;
        }
        if mapped == pages {
            bars.bases[i as usize] = base_va as usize;
            unsafe { BAR_PAGES[i as usize] = mapped as u8; }
        } else {
            // Roll back the partial page list for this BAR.
            unsafe { BAR_FRAME_N = bar_frame_idx[i as usize]; BAR_PAGES[i as usize] = 0; }
        }
        i += if is64 { 2 } else { 1 };
    }
    if bars.bases.iter().all(|&b| b == 0) { return None; }
    Some(bars)
}

/// PCI transport entry: map the granted ECAM/BAR pages (startup cap[4..]) and
/// fill the BarMap. Returns true when a functional PCI transport is up.
pub unsafe fn init_pci_from_caps(cap1: u64, did: u32) -> bool {
    let ecam_cap = startup::cap_slot(4).unwrap_or(0);
    let mut bars_caps = [0u64; 128];
    let mut n = 0usize;
    // BAR frames follow the ECAM page: startup caps 5.. while they are Frames.
    // (virtio-gpu's hostmem BAR4 alone contributes 8 pages for a 32 KiB window.)
    let mut i = 5usize;
    while i < startup::MAX_CAPS {
        let c = match startup::cap_slot(i) { Some(v) => v, None => break };
        if c == 0 || e::debug_cap_identify(c) != 1 { break; }
        if n < bars_caps.len() { bars_caps[n] = c; n += 1; }
        i += 1;
    }
    let bars = match map_transport(ecam_cap, &bars_caps[..n], did) { Some(b) => b, None => return false };
    crate::store_bars(bars);
    let plat_ep = startup::cap_slot(0).unwrap_or(0);
    if !crate::init_dma(cap1, did, plat_ep) { return false; }
    crate::set_pci_mode(true);
    true
}

/// PCI transport for the root task (init): explicit ECAM frame + BAR frames
/// and a DMA RAM untyped (the same untyped path as `init`/`init_dma`).
pub unsafe fn init_pci_caps(ecam_cap: u64, bar_caps: &[u64], dma_cap: u64, did: u32) -> BarMap {
    match map_transport(ecam_cap, bar_caps, did) {
        Some(b) => {
            crate::store_bars(b);
            let _ = crate::init_dma(dma_cap, did, 0);
            b
        }
        None => BarMap::default(),
    }
}
