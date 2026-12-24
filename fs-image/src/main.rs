//! fs-image — ring-3 read-only filesystem server for CUBEIMG1 images.
//!
//! Implements the shared FsSession protocol (`easy_svc::fs`) over an image
//! mapped into this server's VSpace. The backend (`ImageFs`) is in `lib.rs`,
//! the wire handling in `easy_svc::fsd::FsSession`.
//!
//! Startup caps: cap[0] = request endpoint, cap[1] = Reply object,
//! cap[2] = image Frame (mapped RW here, the image itself is read-only).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{fsd, session, startup, Request, Server};

const IMAGE_VA: u64 = 0x7000_0000_0000;
const IMAGE_MAX: usize = 256 << 20;

struct ImageSrv {
    fs: fs_image::ImageFs<'static>,
    sess: fsd::FsSession,
}

impl Server for ImageSrv {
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
            e::console_write(b"[fs-image] missing caps\n");
            e::exit(1);
        }
        let _ = easy_svc::caps::frame_map(img, e::SELF_VSPACE, IMAGE_VA, e::CAP_READ_WRITE, 0);
        let slice: &'static [u8] = core::slice::from_raw_parts(IMAGE_VA as *const u8, IMAGE_MAX);
        let fs = match fs_image::ImageFs::new(slice) {
            Some(f) => f,
            None => { e::console_write(b"[fs-image] bad CUBEIMG1 image\n"); e::exit(1); }
        };
        session::serve(ep, reply, ImageSrv { fs, sess: fsd::FsSession::new() })
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[fs-image] panic\n");
    e::exit(127)
}
