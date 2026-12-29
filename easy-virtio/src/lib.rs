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
#[cfg(target_arch = "riscv64")]
pub const DMA_VA_FIXED: u64 = 0x3D_8000_0000;
#[cfg(not(target_arch = "riscv64"))]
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
    let cap1 = startup::cap_slot(1).unwrap_or(0);
    // cap[0] is the IF_PLATFORM endpoint (kind 22): the platform service owns
    // the device inventory and returns the MMIO Frame cap for our DeviceID.
    // Fall back to the legacy direct device cap/frame when cap[0] is not an
    // endpoint.
    if cap0 != 0 && e::debug_cap_identify(cap0) == 4 {
        if let Some(frame) = platform_device_frame(cap0, did) {
            return init_caps(frame, cap1, did);
        }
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
    if cap1 != 0 {
        let va = DMA_VA_FIXED;
        let _ = easy_svc::caps::frame_map(cap1, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0);
        let pa = e::frame_get_address(cap1).unwrap_or(0);
        let mut total = 2u64 << 20;
        // seL4's largest RAM Frame is 2 MiB, so a larger DMA arena is built
        // from consecutive 2 MiB Frames. Additional DMA Frame caps appear in
        // the startup cap list after the standard server caps (slot 4..) and
        // are mapped contiguously when physically contiguous; merge them into
        // one DMA arena (e.g. virtio-gpu's 3 MiB scanout resource needs 4 MiB).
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
        // Use the arch counter directly: the clock page's `ns` field is only
        // refreshed at each timer tick (10 ms), so polling it makes every
        // `delay_us(50)` spin wait a full tick and slows virtio requests by
        // ~1000x on KVM. `counter_hz` (offset 48) is calibrated at boot.
        //
        // riscv64/aarch64: EL0 access to the time/counter registers is trapped
        // unless the kernel enables the user counter access (riscv mcounteren,
        // aarch64 CNTKCTL_EL1.EL0VCTEN/EL0VTEN). QEMU `-bios none` / the
        // current kernel leaves them disabled, so reading them from a service
        // raises an illegal-instruction/undefined fault. Use the clock page's
        // tick-refreshed `ns` field on those arches.
        #[cfg(target_arch = "x86_64")]
        {
            let hz = unsafe { core::ptr::read_volatile((CLOCK_VA + 48) as *const u64) };
            if hz != 0 {
                let c = arch_counter();
                return (c as u128 * 1_000_000u128 / hz as u128) as u64;
            }
        }
        let ns = unsafe { core::ptr::read_volatile((CLOCK_VA + 56) as *const u64) };
        ns / 1000
    }
}

#[inline]
fn arch_counter() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe { core::arch::x86_64::_rdtsc() }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        // EL0 cannot read CNTVCT_EL0 unless the kernel sets CNTKCTL_EL1.EL0VCTEN;
        // h_now_us falls back to the clock page on aarch64, so never issue it.
        0
    }
    #[cfg(target_arch = "riscv64")]
    unsafe {
        // U-mode cannot execute `rdtime` unless mcounteren.TM is set by the
        // kernel; QEMU M-mode with -bios none leaves mcounteren=0, so an
        // `rdtime` in a service raises an illegal-instruction trap. Read the
        // clock page's last-tick `ns` instead (offset 56), or 0 when the clock
        // page is not mapped.
        let ns = core::ptr::read_volatile((CLOCK_VA + 56) as *const u64);
        let _ = ns;
        // Fall back to a software counter driven by the clock page ticks.
        let ticks = core::ptr::read_volatile(CLOCK_VA as *const u64);
        let _ = ticks;
        0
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
    pub unsafe fn read_at(&self, sector: u64, buf: &mut [u8]) -> bool {
        if buf.is_empty() { return true; }
        let mut done = 0usize;
        while done < buf.len() {
            let n = (buf.len() - done).min(32 * 1024);
            let r = virtio_core::blk_dev::virtio_blk_read(sector + (done / 512) as u64,
                buf[done..].as_mut_ptr(), n);
            if r != n as i32 { return false; }
            done += n;
        }
        true
    }

    /// Write `len` bytes starting at 512-byte `sector` from `buf`.
    pub unsafe fn write_at(&self, sector: u64, buf: &[u8]) -> bool {
        if buf.is_empty() { return true; }
        let mut done = 0usize;
        while done < buf.len() {
            let n = (buf.len() - done).min(32 * 1024);
            let r = virtio_core::blk_dev::virtio_blk_write(sector + (done / 512) as u64,
                buf[done..].as_ptr(), n);
            if r != n as i32 { return false; }
            done += n;
        }
        true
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
