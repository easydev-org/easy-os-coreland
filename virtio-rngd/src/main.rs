//! virtio-rng — ring-3 random-number device server built on virtio-core.
//!
//!   OP_READ (0x40): arg = length, extra cap 0 = mapped buffer VA -> bytes read

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{session, Request, Server};

#[allow(dead_code)]
const OP_READ: u32 = 0x40;

struct RngSrv;

impl Server for RngSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            let len = req.arg as usize;
            if len == 0 { Err(easy_svc::errno::EINVAL) }
            else {
                match easy_svc::ipc::with_recv_frame(&req, true, |va| virtio_core::rng_dev::virtio_rng_read(va, len)) {
                    Some(rc) if rc >= 0 => Ok(rc as u64),
                    Some(_) => Err(easy_svc::errno::EIO),
                    None => Err(easy_svc::errno::EINVAL),
                }
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(4);
        if base == 0 {
            if let Some(bars) = easy_virtio::bars() {
                if virtio_core::rng_dev::virtio_rng_init_pci(easy_virtio::hal(), &bars) != 0 {
                    e::console_write(b"[virtio-rngd] init failed (pci)\n"); e::exit(1);
                }
            } else {
                e::console_write(b"[virtio-rngd] no mmio window\n"); e::exit(1);
            }
        } else if virtio_core::rng_dev::virtio_rng_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-rngd] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-rngd] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, RngSrv)
}

e::easy_entry!(main);
