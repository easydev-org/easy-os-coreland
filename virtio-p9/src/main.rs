//! virtio-p9 — ring-3 9P filesystem transport server on virtio-core (`p9_dev`).
//!
//! Device type 9 (virtio-9p). Unlike the local fs servers (`fs-image`,
//! `fs-minix`, `fs-sqfs`) which implement `FsSession` over a disk image, this
//! server exposes a *remote/host* 9P filesystem to `vfsd` by translating
//! `FsSession` operations into 9P2000 requests through `virtio_core::p9_dev`.
//!
//! RPC: the same FsSession protocol as the fs servers, plus
//!   OP_P9_TAG (0x70): -> mount tag length (tag copied into cap0)
//!   OP_P9_VERSION (0x71): arg = msize -> version string len in cap0
//!   OP_P9_ATTACH (0x72)
//! Files are opened/clunked on the fly per request (no open-file table yet).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{errno, session, Request, Server};

const OP_P9_TAG: u32 = 0x70;
const OP_P9_VERSION: u32 = 0x71;
const OP_P9_ATTACH: u32 = 0x72;

struct P9Srv;

impl Server for P9Srv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_P9_TAG => {
                    let cap = req.word(1) as usize;
                    if cap == 0 { Err(errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, true, |out| virtio_core::p9_dev::virtio_p9_tag(out, cap)) {
                            Some(n) if n >= 0 => Ok(n as u64),
                            Some(_) => Err(errno::EIO),
                            None => Err(errno::EINVAL),
                        }
                    }
                }
                OP_P9_VERSION => {
                    let n = virtio_core::p9_dev::virtio_p9_version(req.arg);
                    if n >= 0 { Ok(n as u64) } else { Err(errno::EIO) }
                }
                OP_P9_ATTACH => {
                    // fid = arg, afid = word1, uname/aname optional (null)
                    let rc = virtio_core::p9_dev::virtio_p9_attach(
                        req.arg, req.word(1) as u32,
                        core::ptr::null(), 0, core::ptr::null(), 0,
                    );
                    if rc >= 0 { Ok(rc as u64) } else { Err(errno::EIO) }
                }
                _ => Err(errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(9);
        if base == 0 { e::console_write(b"[virtio-p9] no mmio window\n"); e::exit(1); }
        if virtio_core::p9_dev::virtio_p9_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-p9] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-p9] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, P9Srv)
}

e::easy_entry!(main);

