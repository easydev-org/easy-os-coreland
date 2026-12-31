//! virtio-balloon — ring-3 memory balloon control server on virtio-core
//! (`balloon_dev`). Device type 5 (cooperative host memory reclaim).
//!
//! RPC:
//!   OP_INFO  (0x80): -> num_pages | actual<<32
//!   OP_INFLATE(0x81): arg = count, cap0 = u32 PFN array VA -> 0
//!   OP_DEFLATE(0x82): same
//!   OP_ACTUAL(0x83): -> current target pages

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{errno, session, Request, Server};

const OP_INFO: u32 = 0x80;
const OP_INFLATE: u32 = 0x81;
const OP_DEFLATE: u32 = 0x82;
const OP_ACTUAL: u32 = 0x83;

struct BalloonSrv;

impl Server for BalloonSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_INFO => {
                    let np = virtio_core::balloon_dev::virtio_balloon_num_pages() as u64;
                    let act = virtio_core::balloon_dev::virtio_balloon_actual() as u64;
                    Ok(np | (act << 32))
                }
                OP_ACTUAL => Ok(virtio_core::balloon_dev::virtio_balloon_actual() as u64),
                OP_INFLATE | OP_DEFLATE => {
                    let count = req.arg as usize;
                    if count == 0 { Err(errno::EINVAL) }
                    else {
                        let rc = easy_svc::ipc::with_recv_frame(&req, false, |va| {
                            let pfns = va as *const u32;
                            if req.op == OP_INFLATE {
                                virtio_core::balloon_dev::virtio_balloon_inflate(pfns, count)
                            } else {
                                virtio_core::balloon_dev::virtio_balloon_deflate(pfns, count)
                            }
                        });
                        match rc {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(errno::EIO),
                            None => Err(errno::EINVAL),
                        }
                    }
                }
                _ => Err(errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(5);
        if base == 0 {
            if let Some(bars) = easy_virtio::bars() {
                if virtio_core::balloon_dev::virtio_balloon_init_pci(easy_virtio::hal(), &bars) != 0 {
                    e::console_write(b"[virtio-balloond] init failed (pci)\n"); e::exit(1);
                }
            } else {
                e::console_write(b"[virtio-balloond] no mmio window\n"); e::exit(1);
            }
        } else if virtio_core::balloon_dev::virtio_balloon_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-balloond] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-balloond] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, BalloonSrv)
}

e::easy_entry!(main);

