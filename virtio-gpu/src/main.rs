//! virtio-gpu — ring-3 display device server built on the external virtio-core.
//!
//! Exposes a 2D framebuffer over the session protocol:
//!   OP_INFO (0x20): -> width | height<<16
//!   OP_FB   (0x21): extra cap 0 = caller framebuffer frame VA -> 0
//!                   (server blits its own framebuffer into the caller frame)
//!   OP_FLUSH(0x22): -> 0
//! The virtio-gpu 2D driver itself is `virtio_core::gpu_dev`.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{session, Request, Server};

const OP_INFO: u32 = 0x20;
const OP_FB: u32 = 0x21;
const OP_FLUSH: u32 = 0x22;

struct GpuSrv;

impl Server for GpuSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_INFO => {
                    let w = virtio_core::gpu_dev::virtio_gpu_width();
                    let h = virtio_core::gpu_dev::virtio_gpu_height();
                    Ok((w as u64) | ((h as u64) << 16))
                }
                OP_FLUSH => {
                    let rc = virtio_core::gpu_dev::virtio_gpu_flush();
                    if rc >= 0 { Ok(0) } else { Err(easy_svc::errno::EIO) }
                }
                OP_FB => {
                    let src = virtio_core::gpu_dev::virtio_gpu_framebuffer();
                    let w = virtio_core::gpu_dev::virtio_gpu_width() as usize;
                    let h = virtio_core::gpu_dev::virtio_gpu_height() as usize;
                    let stride = virtio_core::gpu_dev::virtio_gpu_stride() as usize;
                    if src.is_null() { Err(easy_svc::errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, true, |dst| {
                            let n = h * stride;
                            for i in 0..n.min(w * 4 * h) { *dst.add(i) = *src.add(i); }
                            n as u64
                        }) {
                            Some(n) => Ok(n),
                            None => Err(easy_svc::errno::EINVAL),
                        }
                    }
                }
                _ => Err(easy_svc::errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

#[no_mangle]
pub extern "C" fn _start(_bi: u64) -> ! {
    unsafe {
        let base = easy_virtio::init(16);
        if base == 0 { e::console_write(b"[virtio-gpu] no mmio window\n"); e::exit(1); }
        if virtio_core::gpu_dev::virtio_gpu_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-gpu] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-gpu] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, GpuSrv)
}


