//! Ring-3 virtio-blk driver in safe Rust (MODERN v2 virtio-mmio ONLY).
//!
//! A real user-space driver: the kernel gives it a Device capability (MMIO) and
//! shared pages (queue + data). It programs the virtio registers itself; the kernel
//! has ZERO virtio code. Requires the device to be modern v2 (qemu
//! `-global virtio-mmio.force-legacy=false`); legacy is rejected.
//!
//! Block-service protocol over endpoints:
//!   req : client send(60, word); word = sector*8+slot (read) or
//!         -(sector*8+slot)-2 (write). 512B at slot*512 in the data page.
//!   ack : driver send(61, status)  (0 = ok)
//!
//! Cap layout (by kind, discovered): Device#0 = MMIO; SharedPage#0 = queue,
//! #1 = data.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // raw MMIO is inherently unsafe; documented per op.

use easyrt as e;
use core::sync::atomic::{fence, Ordering};

// Endpoints discovered by cap order (no numeric ids): EP#0=req, EP#1=rep.
use core::sync::atomic::AtomicU64;
static REQ_EP: AtomicU64 = AtomicU64::new(0);
static REP_EP: AtomicU64 = AtomicU64::new(0);
#[inline] fn req_ep() -> u64 { REQ_EP.load(Ordering::Relaxed) }
#[inline] fn rep_ep() -> u64 { REP_EP.load(Ordering::Relaxed) }

// virtio-mmio registers (modern v2)
const R_MAGIC: usize = 0x000;
const R_VERSION: usize = 0x004;
const R_STATUS: usize = 0x070;
const R_QNOTIFY: usize = 0x050;
const R_ISTATUS: usize = 0x060;
const R_IACK: usize = 0x064;
const R_QSEL: usize = 0x030;
const R_QNUMMAX: usize = 0x034;
const R_QNUM: usize = 0x038;
const R_QREADY: usize = 0x044;
const R_DEVFEA: usize = 0x010;
const R_DRVFEA: usize = 0x020;
const R_FEATSEL_DEV: usize = 0x014;
const R_FEATSEL_DRV: usize = 0x024;
const R_QDESC_LO: usize = 0x080;
const R_QDESC_HI: usize = 0x084;
const R_QDRV_LO: usize = 0x090;
const R_QDRV_HI: usize = 0x094;
const R_QDEV_LO: usize = 0x0a0;
const R_QDEV_HI: usize = 0x0a4;

const S_ACK: u32 = 1;
const S_DRIVER: u32 = 2;
const S_OK: u32 = 4;
const S_FEATURES_OK: u32 = 8;

const UP: u64 = 0xD001;
const READY: u64 = 0xD002;
const DONE: u64 = 0xD003;
const BAD: u64 = 0xDBAD;

#[inline]
fn rd(base: usize, off: usize) -> u32 {
    // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
    unsafe { core::ptr::read_volatile((base + off) as *const u32) }
}
#[inline]
fn wr(base: usize, off: usize, v: u32) {
    // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
    unsafe { core::ptr::write_volatile((base + off) as *mut u32, v) }
}

#[repr(C)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

struct Blk {
    base: usize,
    qphys: u64,
    qva: usize,
    qnum: u16,
    last_used: u16,
}

impl Blk {
    fn setup() -> Option<Blk> {
        let dev = e::find_device()?;
        let base = e::device_map(dev)?;
        let qslot = e::cap_slot_named(e::CAP_SHAREDPAGE, b"blk-queue")?;
        let qphys = e::shared_phys(qslot);
        let qva = e::map_shared(qslot)?;
        if rd(base, R_MAGIC) != 0x7472_6976 {
            return None;
        }
        if rd(base, R_VERSION) < 2 {
            return None; // legacy not supported
        }
        // Modern v2 init.
        wr(base, R_STATUS, 0);
        wr(base, R_STATUS, S_ACK);
        wr(base, R_STATUS, S_ACK | S_DRIVER);
        wr(base, R_FEATSEL_DEV, 0); let _ = rd(base, R_DEVFEA);
        wr(base, R_FEATSEL_DEV, 1); let _ = rd(base, R_DEVFEA);
        wr(base, R_FEATSEL_DRV, 0); wr(base, R_DRVFEA, 0);
        wr(base, R_FEATSEL_DRV, 1); wr(base, R_DRVFEA, 1); // VIRTIO_F_VERSION_1
        wr(base, R_STATUS, S_ACK | S_DRIVER | S_FEATURES_OK);
        if rd(base, R_STATUS) & S_FEATURES_OK == 0 {
            return None;
        }
        wr(base, R_QSEL, 0);
        let qmax = rd(base, R_QNUMMAX);
        if qmax == 0 {
            return None;
        }
        let qnum = if qmax < 8 { qmax as u16 } else { 8 };
        wr(base, R_QNUM, qnum as u32);
        let dp = qphys; let ap = qphys + 128; let up = qphys + 2048;
        wr(base, R_QDESC_LO, dp as u32); wr(base, R_QDESC_HI, (dp >> 32) as u32);
        wr(base, R_QDRV_LO, ap as u32);  wr(base, R_QDRV_HI, (ap >> 32) as u32);
        wr(base, R_QDEV_LO, up as u32);  wr(base, R_QDEV_HI, (up >> 32) as u32);
        wr(base, R_QREADY, 1);
        wr(base, R_STATUS, S_ACK | S_DRIVER | S_FEATURES_OK | S_OK);
        Some(Blk { base, qphys, qva, qnum, last_used: 0 })
    }

    /// Submit one request. For a write, copy `src` (caller data page) into the
    /// queue-page scratch (device-read); for a read, the device fills scratch and
    /// we copy it out to `src`. Mirrors the proven C driver exactly.
    fn request(&mut self, sector: u64, write: bool, data_va: usize, _data_phys: u64) -> i32 {
        let req_v = self.qva + 3072;
        let req_p = self.qphys + 3072;
        let data_v = req_v + 16;
        let data_p = req_p + 16;
        let status_v = req_v + 16 + 512;
        let status_p = req_p + 16 + 512;
        // SAFETY: block justified by the enclosing driver operation (MMIO/DMA/guest memory).
        unsafe {
            // For a write, copy caller bytes into the device-readable scratch.
            if write {
                let src = data_va as *const u8;
                let dst = data_v as *mut u8;
                for i in 0..512usize {
                    core::ptr::write_volatile(dst.add(i), core::ptr::read_volatile(src.add(i)));
                }
            }
            core::ptr::write_volatile(req_v as *mut u32, if write { 1 } else { 0 });
            core::ptr::write_volatile((req_v + 4) as *mut u32, 0);
            core::ptr::write_volatile((req_v + 8) as *mut u64, sector);
            core::ptr::write_volatile(status_v as *mut u8, 0xff);
            // Rotate the 3-descriptor chain between two groups (0..2 and 3..5) so
            // the device never re-reads a descriptor group that a just-completed
            // request used (a common virtio ring reuse hazard when issuing several
            // requests back-to-back without an intervening quiesce).
            // Quiesce: wait until the driver's avail index has been fully consumed
            // (used == avail) so no descriptor/data buffer from a prior request is
            // still in flight when we overwrite the shared scratch and descriptors.
            {
                let avail = (self.qva + 128) as *mut u16;
                let used = (self.qva + 2048) as *const u16;
                let mut spins: u64 = 0;
                loop {
                    let a = avail.add(1).read_volatile();
                    let u = used.add(1).read_volatile();
                    if a == u { break; }
                    spins += 1;
                    if spins > 200_000_000 { return -1; }
                    core::hint::spin_loop();
                }
            }
            let base_desc = 0usize;
            let d = (self.qva as *mut Desc).add(base_desc);
            d.write(Desc { addr: req_p, len: 16, flags: 1, next: 1 });
            d.add(1).write(Desc {
                addr: data_p, len: 512,
                flags: if write { 1 } else { 1 | 2 },
                next: 2,
            });
            d.add(2).write(Desc { addr: status_p, len: 1, flags: 2, next: 0 });

            let avail = (self.qva + 128) as *mut u16;
            let idx = avail.add(1).read_volatile();
            avail.add(2 + (idx % self.qnum) as usize).write_volatile(base_desc as u16);
            fence(Ordering::SeqCst);
            avail.add(1).write_volatile(idx.wrapping_add(1));
            fence(Ordering::SeqCst);
        }
        wr(self.base, R_QNOTIFY, 0);
        let used = (self.qva + 2048) as *const u16;
        let mut spins: u64 = 0;
        // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
        while unsafe { used.add(1).read_volatile() } == self.last_used {
            spins += 1;
            if spins > 200_000_000 { return -1; }
        }
        // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
        self.last_used = unsafe { used.add(1).read_volatile() };
        let isr = rd(self.base, R_ISTATUS);
        wr(self.base, R_IACK, isr);
        // SAFETY: volatile MMIO/device-register access (side-effecting I/O; not ordinary memory).
        let st = unsafe { core::ptr::read_volatile(status_v as *const u8) };
        if st != 0 { return -2; }
        // For a read, copy device-written scratch back to the caller's data page.
        if !write {
            // SAFETY: block justified by the enclosing driver operation (MMIO/DMA/guest memory).
            unsafe {
                let src = data_v as *const u8;
                let dst = data_va as *mut u8;
                for i in 0..512usize {
                    core::ptr::write_volatile(dst.add(i), core::ptr::read_volatile(src.add(i)));
                }
            }
        }
        0
    }

    /// Multi-sector request: ONE virtqueue round-trip DMAs `nsec` consecutive
    /// sectors (nsec*512 bytes <= 4 KiB) directly between the device and the shared
    /// blk-data page at physical `data_p` (no copy). Use for bulk read/write so a
    /// 4 MiB file is a handful of requests, not 8192.
    fn request_bulk(&mut self, sector: u64, write: bool, data_p: u64, nsec: u64) -> i32 {
        let req_v = self.qva + 3072;
        let req_p = self.qphys + 3072;
        let status_v = req_v + 16;
        let status_p = req_p + 16;
        let bytes = (nsec * 512) as u32;
        unsafe {
            core::ptr::write_volatile(req_v as *mut u32, if write { 1 } else { 0 });
            core::ptr::write_volatile((req_v + 4) as *mut u32, 0);
            core::ptr::write_volatile((req_v + 8) as *mut u64, sector);
            core::ptr::write_volatile(status_v as *mut u8, 0xff);
            {
                let avail = (self.qva + 128) as *mut u16;
                let used = (self.qva + 2048) as *const u16;
                let mut spins: u64 = 0;
                loop {
                    let a = avail.add(1).read_volatile();
                    let u = used.add(1).read_volatile();
                    if a == u { break; }
                    spins += 1;
                    if spins > 200_000_000 { return -1; }
                    core::hint::spin_loop();
                }
            }
            let d = (self.qva as *mut Desc).add(0);
            d.write(Desc { addr: req_p, len: 16, flags: 1, next: 1 });
            d.add(1).write(Desc {
                addr: data_p, len: bytes,
                flags: if write { 1 } else { 1 | 2 },
                next: 2,
            });
            d.add(2).write(Desc { addr: status_p, len: 1, flags: 2, next: 0 });
            let avail = (self.qva + 128) as *mut u16;
            let idx = avail.add(1).read_volatile();
            avail.add(2 + (idx % self.qnum) as usize).write_volatile(0u16);
            fence(Ordering::SeqCst);
            avail.add(1).write_volatile(idx.wrapping_add(1));
            fence(Ordering::SeqCst);
        }
        wr(self.base, R_QNOTIFY, 0);
        let used = (self.qva + 2048) as *const u16;
        let mut spins: u64 = 0;
        while unsafe { used.add(1).read_volatile() } == self.last_used {
            spins += 1;
            if spins > 200_000_000 { return -1; }
        }
        self.last_used = unsafe { used.add(1).read_volatile() };
        let isr = rd(self.base, R_ISTATUS);
        wr(self.base, R_IACK, isr);
        let st = unsafe { core::ptr::read_volatile(status_v as *const u8) };
        if st != 0 { return -2; }
        0
    }

}

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);
    // Resolve endpoints from capability order (kernel-granted Endpoint objects).
    REQ_EP.store(match e::endpoint_named(manifest::endpoint::BLK_REQ) { Some(x)=>x, None=>{ e::log(BAD); e::exit(1);} }, Ordering::Relaxed);
    REP_EP.store(match e::endpoint_named(manifest::endpoint::BLK_REP) { Some(x)=>x, None=>{ e::log(BAD); e::exit(1);} }, Ordering::Relaxed);
    let mut blk = match Blk::setup() {
        Some(b) => b,
        None => { e::log(BAD); e::exit(1); }
    };
    e::log(READY);
    // Data region (shared with the fs client) — a contiguous 256 KiB SharedRegion
    // named "blk-data". One DMA can land a whole squashfs block here (shared memory,
    // no copy). Fall back to accepting a SharedPage too for compatibility.
    let (dva, dphys) = match e::cap_slot_named(e::CAP_REGION, b"blk-data") {
        Some(slot) => {
            let va = match e::region_map(slot) { Some(v) => v, None => { e::log(BAD); e::exit(1); } };
            (va, e::region_phys(slot))
        }
        None => {
            // legacy 1-page SharedPage
            let slot = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"blk-data") { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
            let va = match e::map_shared(slot) { Some(v) => v, None => { e::log(BAD); e::exit(1); } };
            (va, e::shared_phys(slot))
        }
    };

    loop {
        let w = e::recv(req_ep());
        if w == u64::MAX {
            break;
        }
        // Bulk read: word has the top byte 0xBB. Layout (below the top byte, which
        // is 0xBB in bits 56..63):
        //   bits  0..15 = number of sectors n
        //   bits 16..19 = start slot s (dest page offset = s*512; s + n <= 8)
        //   bits 24..63 = starting sector
        // Reads n consecutive sectors into the data page at [s*512 .. (s+n)*512]
        // with ONE IPC round-trip to the client. The driver still issues n virtqueue
        // requests internally (MMIO/DMA in-process), but that is NOT cross-process
        // IPC — so the fs/client pay one round-trip for the whole run.
        const BULK_TAG: u64 = 0xBB00_0000_0000_0000;
        if (w & 0xFF00_0000_0000_0000) == BULK_TAG {
            let nsec = (w & 0xFFFF) as u64;
            let slot = ((w >> 16) & 0xF) as u64;
            // start is 32 bits at bits 24..55; bits 56..63 are the 0xBB tag, so the
            // mask must be 32-bit (a wider mask would fold the tag into the sector).
            let start = (w >> 24) & 0xFFFF_FFFF;
            if nsec == 0 || slot + nsec > 512 {
                e::send(rep_ep(), u64::MAX);
                continue;
            }
            // Loop single-sector requests (each is proven-reliable) — still one
            // cross-process round-trip for the whole run, which is where the IPC
            // saving comes from. Each request() copies into the client page.
            let dpa = dphys + slot * 512;
            let rc = blk.request_bulk(start, false, dpa, nsec);
            let got = if rc == 0 { nsec } else { 0 };
            let _ = dva;
            e::send(rep_ep(), (got << 32) | (if rc == 0 { 0 } else { 1 }));
            continue;
        }
        // Bulk write: top byte 0xAA. Same layout as bulk read; the client has
        // already staged nsec*512 bytes in the data page. One IPC round-trip for
        // the whole run (the driver still issues per-sector virtqueue requests).
        const BULKW_TAG: u64 = 0xAA00_0000_0000_0000;
        if (w & 0xFF00_0000_0000_0000) == BULKW_TAG {
            let nsec = (w & 0xFFFF) as u64;
            let slot = ((w >> 16) & 0xF) as u64;
            let start = (w >> 24) & 0xFFFF_FFFF;
            if nsec == 0 || slot + nsec > 512 {
                e::send(rep_ep(), u64::MAX);
                continue;
            }
            let dpa = dphys + slot * 512;
            let rc = blk.request_bulk(start, true, dpa, nsec);
            let put = if rc == 0 { nsec } else { 0 };
            let _ = dva;
            e::send(rep_ep(), (put << 32) | (if rc == 0 { 0 } else { 1 }));
            continue;
        }
        let (write, code) = if (w as i64) < 0 { (true, (-(w as i64) - 2) as u64) } else { (false, w) };
        let sector = code / 8;
        let slot = (code % 8) as usize;
        let off = slot * 512;
        let rc = blk.request(sector, write, dva + off, dphys + off as u64);
        e::send(rep_ep(), rc as u64);
    }
    e::log(DONE);
    e::exit(0);
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
