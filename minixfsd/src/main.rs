//! fs-minix — ring-3 read/write Minix v1 filesystem server.
//!
//! Backend `MinixFs<BlockDev>` lives in `lib.rs` (also used by host tests);
//! the wire protocol is the shared `easy_svc::fsd::FsSession` dispatcher.
//!
//! Startup caps: cap[0] = request endpoint, cap[1] = Reply object,
//! cap[2] = the `virtio-blkd` (`IF_BLK_REQ`, kind 3) endpoint. The Minix
//! filesystem lives in the disk's persistent data region (after the boot and
//! store regions), so it survives a reboot on the same disk image. A 4 KiB
//! RAM Frame (retyped from the declared untyped) is the data buffer for the
//! block RPCs.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{fsd, ipc, session, startup, Request, Server};

/// Wire protocol of `virtio-blkd` (`IF_BLK_REQ`, interface kind 3):
///   READ  (0x01): word0 = sector, word1 = byte count, extra cap = data Frame
///   WRITE (0x02): same
///   INFO  (0x04): -> capacity | block_size<<48
const BLK_READ: u64 = 0x01;
const BLK_WRITE: u64 = 0x02;
const BLK_INFO: u64 = 0x04;

/// 1 KiB block device over a mapped image frame (cap[2]).
#[allow(dead_code)]
struct FrameDev { base: *mut u8, nblocks: usize }

impl minixfsd::BlockDev for FrameDev {
    fn read_block(&mut self, blk: u32, out: &mut [u8; minixfsd::BS]) -> bool {
        let blk = blk as usize;
        if blk >= self.nblocks { return false; }
        unsafe {
            let src = self.base.add(blk * minixfsd::BS);
            for i in 0..minixfsd::BS { out[i] = *src.add(i); }
        }
        true
    }
    fn write_block(&mut self, blk: u32, data: &[u8; minixfsd::BS]) -> bool {
        let blk = blk as usize;
        if blk >= self.nblocks { return false; }
        unsafe {
            let dst = self.base.add(blk * minixfsd::BS);
            for i in 0..minixfsd::BS { *dst.add(i) = data[i]; }
        }
        true
    }
}

/// 1 KiB block device over the `virtio-blkd` server endpoint (IF_BLK_REQ).
/// Each 1 KiB Minix block is one sector-aligned read/write; the data travels
/// through a 4 KiB scratch Frame handed to virtio-blkd as an extra cap (the
/// server maps it into its own VSpace and does the virtio DMA zero-copy).
/// `nblocks` is the Minix partition size (blocks; 0 = unknown/unformatted).
struct BlkDev { ep: u64, nblocks: u32, frame: u64, va: *mut u8 }

/// The persistent data region starts at disk block `DATA_START` (512-byte
/// sectors) = `1 (disk superblock) + 512 (boot) + 1024 (store)`, the same
/// three-region layout `stored` uses. The Minix filesystem is laid out there
/// so the boot region (manifest/generations) and the content store are never
/// overwritten by filesystem block 0/1.
const DATA_START: u64 = 1 + 512 + 1024;

impl BlkDev {
    fn info(&mut self) -> Option<(u64, u64)> {
        let m = unsafe { ipc::call(self.ep, BLK_INFO, &[], &[]) };
        let r = m.get(0);
        if r & (1u64 << 63) != 0 { return None; }
        Some((r & ((1u64 << 48) - 1), (r >> 48) & 0xffff))
    }
    fn rw(&mut self, write: bool, blk: u32, len: usize) -> bool {
        // The scratch Frame is 4 KiB; each request is one 1 KiB Minix block at
        // 512-byte sector `DATA_START + blk*2`.
        if len == 0 || len > 4096 { return false; }
        let sector = DATA_START + (blk as u64) * 2;
        let op = if write { BLK_WRITE } else { BLK_READ };
        let m = unsafe { ipc::call(self.ep, op, &[sector, len as u64], &[self.frame]) };
        let r = m.get(0);
        (r & (1u64 << 63)) == 0 && r != 0
    }
}

impl minixfsd::BlockDev for BlkDev {
    fn read_block(&mut self, blk: u32, out: &mut [u8; minixfsd::BS]) -> bool {
        if !self.rw(false, blk, minixfsd::BS) { return false; }
        unsafe {
            for i in 0..minixfsd::BS { out[i] = *self.va.add(i); }
        }
        true
    }
    fn write_block(&mut self, blk: u32, data: &[u8; minixfsd::BS]) -> bool {
        unsafe {
            for i in 0..minixfsd::BS { *self.va.add(i) = data[i]; }
        }
        self.rw(true, blk, minixfsd::BS)
    }
}

struct MinixSrv {
    fs: minixfsd::MinixFs<BlkDev>,
    sess: fsd::FsSession,
}

impl Server for MinixSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        // Bulk data travels as a Frame capability (seL4 extra cap); the kernel
        // installs it into the server receive slot (req.cap(0)).
        let len = req.word(2) as usize;
        let rep = unsafe { self.sess.handle_frame(&mut self.fs, &req, len) };
        session::Action::Reply(rep)
    }
}

#[cfg(target_arch = "riscv64")]
const IMAGE_VA: u64 = 0x3D_8000_0000;
#[cfg(not(target_arch = "riscv64"))]
const IMAGE_VA: u64 = 0x7000_0000_0000;
#[allow(dead_code)]
const IMAGE_SIZE: usize = 16 << 20;

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let reply = startup::cap_slot(1).unwrap_or(0);
        // Standard block device: IF_BLK_REQ (kind 3, `virtio-blkd`) at cap[2].
        let blk_ep = startup::cap_slot(2).unwrap_or(0);
        if ep == 0 || reply == 0 || blk_ep == 0 {
            e::console_write(b"[minixfsd] missing caps\n");
            e::exit(1);
        }
        // 4 KiB data Frame for the virtio-blkd RPCs (mapped at IMAGE_VA).
        let frame = match easy_svc::caps::create_frame() {
            Ok(f) => f,
            Err(_) => { e::console_write(b"[minixfsd] frame alloc failed\n"); e::exit(1); }
        };
        if easy_svc::caps::frame_map(frame, e::SELF_VSPACE, IMAGE_VA, e::CAP_READ_WRITE, 0).is_err() {
            e::console_write(b"[minixfsd] frame map failed\n");
            e::exit(1);
        }
        let mut dev = BlkDev { ep: blk_ep, nblocks: 0, frame, va: IMAGE_VA as *mut u8 };
        let (cap_sectors, _bs) = match dev.info() {
            Some(v) => v,
            None => { e::console_write(b"[minixfsd] no block device info\n"); e::exit(1); }
        };
        if cap_sectors == 0 { e::console_write(b"[minixfsd] zero block device\n"); e::exit(1); }
        // Minix blocks live in the data region after the boot/store regions.
        let total_blocks = (cap_sectors.saturating_sub(DATA_START) / 2) as usize;
        dev.nblocks = total_blocks.min(u32::MAX as usize) as u32;
        // A blank (never formatted) disk is formatted as a fresh Minix v1
        // filesystem; a populated disk is mounted as-is (P3.11: the writable
        // data disk now lives on the virtio-blk disk and survives reboot).
        let fs = match minixfsd::MinixFs::new(dev) {
            Some(f) => f,
            None => {
                let dev2 = BlkDev { ep: blk_ep, nblocks: total_blocks.min(u32::MAX as usize) as u32, frame, va: IMAGE_VA as *mut u8 };
                match minixfsd::MinixFs::format(dev2, total_blocks) {
                    Some(f) => f,
                    None => { e::console_write(b"[minixfsd] bad minix disk\n"); e::exit(1); }
                }
            }
        };
        session::serve(ep, reply, MinixSrv { fs, sess: fsd::FsSession::new() })
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[minixfsd] panic\n");
    e::exit(127)
}
