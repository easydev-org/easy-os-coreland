//! fs-minix — ring-3 read/write Minix v1 filesystem server.
//!
//! Backend `MinixFs<BlockDev>` lives in `lib.rs` (also used by host tests);
//! the wire protocol is the shared `easy_svc::fsd::FsSession` dispatcher.
//!
//! Startup caps: cap[0] = request endpoint, cap[1] = Reply object,
//! cap[2] = the block device; in this repo that is the `virtio-blk` server's
//! endpoint (or an in-memory image for tests). The filesystem is served from
//! a block cache backed by that device.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{fsd, session, startup, Request, Server};

/// 1 KiB block device over a mapped image frame (cap[2]).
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

struct MinixSrv {
    fs: minixfsd::MinixFs<FrameDev>,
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
const IMAGE_SIZE: usize = 16 << 20;

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let reply = startup::cap_slot(1).unwrap_or(0);
        let img = startup::cap_slot(2).unwrap_or(0);
        if ep == 0 || reply == 0 || img == 0 {
            e::console_write(b"[minixfsd] missing caps\n");
            e::exit(1);
        }
        let _ = easy_svc::caps::frame_map(img, e::SELF_VSPACE, IMAGE_VA, e::CAP_READ_WRITE, 0);
        let dev = FrameDev { base: IMAGE_VA as *mut u8, nblocks: IMAGE_SIZE / minixfsd::BS };
        // A blank (never formatted) image is formatted as a fresh Minix v1
        // filesystem; a populated image is mounted as-is (P3.11: writable
        // data disk that persists across service restarts on the same Frame).
        let fs = match minixfsd::MinixFs::new(dev) {
            Some(f) => f,
            None => {
                let dev2 = FrameDev { base: IMAGE_VA as *mut u8, nblocks: IMAGE_SIZE / minixfsd::BS };
                match minixfsd::MinixFs::format(dev2, IMAGE_SIZE / minixfsd::BS) {
                    Some(f) => f,
                    None => { e::console_write(b"[minixfsd] bad minix image\n"); e::exit(1); }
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
