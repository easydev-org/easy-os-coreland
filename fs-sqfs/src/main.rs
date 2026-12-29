//! fs-sqfs — ring-3 read-only SquashFS v4 filesystem server.
//!
//! Backend `SqfsFs<Image>` lives in `lib.rs` (shared with host tests); the
//! wire protocol is the shared `easy_svc::fsd::FsSession` dispatcher.
//!
//! Startup caps: cap[0] = request endpoint, cap[1] = Reply object,
//! cap[2] = image Frame (mapped read-only here; expected to be the squashfs
//! image, e.g. a read/write partition or a fixed image).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{fsd, session, startup, Request, Server};

#[cfg(target_arch = "riscv64")]
const IMAGE_VA: u64 = 0x3D_8000_0000;
#[cfg(not(target_arch = "riscv64"))]
const IMAGE_VA: u64 = 0x7000_0000_0000;

struct FrameImg { base: *const u8, len: usize }

impl fs_sqfs::Image for FrameImg {
    fn read_at(&mut self, off: u64, out: &mut [u8]) -> Result<(), ()> {
        let o = off as usize;
        if o.checked_add(out.len()).map(|e| e > self.len).unwrap_or(true) { return Err(()); }
        unsafe { core::ptr::copy_nonoverlapping(self.base.add(o), out.as_mut_ptr(), out.len()); }
        Ok(())
    }
    fn len(&self) -> u64 { self.len as u64 }
}

struct SqfsSrv {
    fs: fs_sqfs::SqfsFs<FrameImg>,
    sess: fsd::FsSession,
}

impl Server for SqfsSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        // Bulk data travels as a Frame capability (seL4 extra cap); the kernel
        // installs it into the server receive slot (req.cap(0)).
        let len = req.word(2) as usize;
        let rep = unsafe { self.sess.handle_frame(&mut self.fs, &req, len) };
        session::Action::Reply(rep)
    }
}

fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let reply = startup::cap_slot(1).unwrap_or(0);
        let img = startup::cap_slot(2).unwrap_or(0);
        if ep == 0 || reply == 0 || img == 0 {
            e::console_write(b"[fs-sqfs] missing caps\n");
            e::exit(1);
        }
        // Map the image frame and bound all reads by the superblock's
        // bytes_used (offset 40), so the server never touches unmapped pages.
        let _ = easy_svc::caps::frame_map(img, e::SELF_VSPACE, IMAGE_VA, e::CAP_READ_WRITE, 0);
        let base = IMAGE_VA as *const u8;
        let magic = core::slice::from_raw_parts(base, 4);
        if magic != b"hsqs" {
            e::console_write(b"[fs-sqfs] bad squashfs magic\n");
            e::exit(1);
        }
        let sb = core::slice::from_raw_parts(base, 96);
        let bytes_used = u64::from_le_bytes(sb[40..48].try_into().unwrap()) as usize;
        if bytes_used < 96 {
            e::console_write(b"[fs-sqfs] bad squashfs superblock\n");
            e::exit(1);
        }
        let fs = match fs_sqfs::SqfsFs::new(FrameImg { base, len: bytes_used }) {
            Some(f) => f,
            None => { e::console_write(b"[fs-sqfs] unsupported squashfs\n"); e::exit(1); }
        };
        session::serve(ep, reply, SqfsSrv { fs, sess: fsd::FsSession::new() })
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[fs-sqfs] panic\n");
    e::exit(127)
}
