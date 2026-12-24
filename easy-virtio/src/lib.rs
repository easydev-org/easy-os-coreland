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

use core::sync::atomic::{AtomicU64, Ordering};
use easyrt as e;
use easy_svc::startup;
use virtio_core::hal::{DmaBuf, HalTable};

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
pub const DMA_VA_FIXED: u64 = 0x7000_0000_0000;

static MMIO_BASE: AtomicU64 = AtomicU64::new(0);
static DMA_VA: AtomicU64 = AtomicU64::new(0);
static DMA_PA: AtomicU64 = AtomicU64::new(0);
static DMA_LEN: AtomicU64 = AtomicU64::new(0);
static DMA_OFF: AtomicU64 = AtomicU64::new(0);
static DMA_FRAME: AtomicU64 = AtomicU64::new(0);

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
    let mut page_va = 0u64;
    if cap0 != 0 {
        match e::debug_cap_identify(cap0) {
            // 2 = untyped_cap (device untyped): retype one Frame and Page_Map it.
            2 => {
                if let Ok(frame) = easy_svc::caps::create_frame_from(cap0) {
                    if e::frame_map(frame, e::SELF_VSPACE, MMIO_VA, e::CAP_READ_WRITE, 0).is_ok() {
                        page_va = MMIO_VA;
                    }
                }
            }
            // 1 = frame_cap (retyped from the device untyped by init).
            1 => {
                if e::frame_map(cap0, e::SELF_VSPACE, MMIO_VA, e::CAP_READ_WRITE, 0).is_ok() {
                    page_va = MMIO_VA;
                }
            }
            // Any other non-zero value is treated as a ready-mapped VA.
            _ => page_va = cap0,
        }
    }
    let mmio_va = if page_va != 0 { find_window(page_va, did) } else { 0 };
    MMIO_BASE.store(mmio_va, Ordering::Relaxed);
    if let Some(cap) = startup::cap_slot(1) {
        if cap != 0 {
            let va = DMA_VA_FIXED;
            let _ = e::frame_map(cap, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0);
            let pa = e::frame_get_address(cap).unwrap_or(0);
            let sz = 2u64 << 20;
            DMA_VA.store(va, Ordering::Relaxed);
            DMA_PA.store(pa, Ordering::Relaxed);
            DMA_LEN.store(sz, Ordering::Relaxed);
            DMA_OFF.store(0, Ordering::Relaxed);
            DMA_FRAME.store(cap, Ordering::Relaxed);
        }
    }
    mmio_va
}

pub unsafe fn mmio_base() -> u64 { MMIO_BASE.load(Ordering::Relaxed) }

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
    DMA_OFF.store(end, Ordering::Relaxed);
    Some(DmaBuf { virt: (va + start) as *mut u8, dma: pa + start, len })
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
unsafe extern "C" fn h_pci_r(_: *mut core::ffi::c_void, _o: u16, _l: u8) -> u32 { 0 }
unsafe extern "C" fn h_pci_w(_: *mut core::ffi::c_void, _o: u16, _l: u8, _v: u32) {}
unsafe extern "C" fn h_dma_alloc(_: *mut core::ffi::c_void, len: usize, align: usize, out: *mut DmaBuf) -> bool {
    match dma_alloc(len, align) { Some(b) => { *out = b; true }, None => false }
}
unsafe extern "C" fn h_dma_free(_: *mut core::ffi::c_void, b: *const DmaBuf) { dma_free(*b); }
unsafe extern "C" fn h_sync(_: *mut core::ffi::c_void, _b: *const DmaBuf) {}

#[cfg(target_arch = "x86_64")]
const CLOCK_VA: u64 = 0x80_2000_0000;
#[cfg(target_arch = "aarch64")]
const CLOCK_VA: u64 = 0x80_2000_0000;
#[cfg(target_arch = "riscv64")]
const CLOCK_VA: u64 = 0x23_0000_0000;

/// Monotonic microseconds. Bare metal reads the kernel's read-only clock page
/// at CLOCK_VA; base-linux uses the host monotonic clock.
extern "C" fn h_now_us(_: *mut core::ffi::c_void) -> u64 {
    #[cfg(target_os = "linux")]
    { easyrt::linux::mono_ns() / 1000 }
    #[cfg(not(target_os = "linux"))]
    {
        let ns = unsafe { core::ptr::read_volatile((CLOCK_VA + 56) as *const u64) };
        ns / 1000
    }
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
