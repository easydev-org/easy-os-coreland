//! virtio-gpu — ring-3 display device server built on the external virtio-core.
//!
//! Exposes a 2D framebuffer over the session protocol:
//!   OP_INFO (0x20): -> width | height<<16
//!   OP_FB   (0x21): extra cap 0 = caller framebuffer frame VA -> 0
//!                   (server blits its own framebuffer into the caller frame)
//!   OP_FLUSH(0x22): -> 0
//!   OP_PRESENT_FRAME(0x23): extra cap 0 = source Frame,
//!                           word0 = destination offset in the scanout fb,
//!                           word1 = source offset in the Frame,
//!                           word2 = byte length -> 0
//!                           (copies a region of a caller Frame into the
//!                           scanout framebuffer; displayd sends each 2 MiB
//!                           arena segment and then calls OP_FLUSH)
//! The virtio-gpu 2D driver itself is `virtio_core::gpu_dev`.
//!
//! Startup: reads `DISPLAY_GEO=<w>:<h>:<bpp>` from the startup env (set by
//! `virtio-gpu/service.ncl`, matching displayd's geometry) and calls
//! `virtio_gpu_framebuffer_init(w, h)` so a 2D scanout resource exists and
//! QEMU's display is active. Without a geometry it queries the device's
//! preferred mode (`virtio_gpu_display_info`), defaulting to 1024x768.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{session, Request, Server};

const OP_INFO: u32 = 0x20;
const OP_FB: u32 = 0x21;
const OP_FLUSH: u32 = 0x22;
const OP_PRESENT_FRAME: u32 = 0x23;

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
                OP_PRESENT_FRAME => {
                    let dst_off = req.word(0) as usize;
                    let src_off = req.word(1) as usize;
                    let len = req.word(2) as usize;
                    let src = virtio_core::gpu_dev::virtio_gpu_framebuffer();
                    let w = virtio_core::gpu_dev::virtio_gpu_width() as usize;
                    let h = virtio_core::gpu_dev::virtio_gpu_height() as usize;
                    let stride = virtio_core::gpu_dev::virtio_gpu_stride() as usize;
                    let total = h * stride;
                    if src.is_null() || w == 0 || h == 0 || total == 0 || len == 0
                        || dst_off > total || len > total - dst_off
                    {
                        Err(easy_svc::errno::EINVAL)
                    } else {
                        match easy_svc::ipc::with_recv_frame(&req, false, |va| {
                            let s = va.add(src_off);
                            let d = src.add(dst_off);
                            for i in 0..len { *d.add(i) = *s.add(i); }
                        }) {
                            Some(()) => Ok(0),
                            None => Err(easy_svc::errno::EINVAL),
                        }
                    }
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

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(16);
        if base == 0 {
            if let Some(bars) = easy_virtio::bars() {
                if virtio_core::gpu_dev::virtio_gpu_init_pci(easy_virtio::hal(), &bars) != 0 {
                    e::console_write(b"[virtio-gpud] init failed (pci)\n"); e::exit(1);
                }
            } else {
                e::console_write(b"[virtio-gpud] no mmio window\n"); e::exit(1);
            }
        } else if virtio_core::gpu_dev::virtio_gpu_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-gpud] init failed\n"); e::exit(1);
        }
        // Geometry: DISPLAY_GEO=<w>:<h>:<bpp> from the startup env, else the
        // device's preferred mode, else 1024x768.
        let mut w = 0u32;
        let mut h = 0u32;
        for i in 0..8 {
            let mut buf = [0u8; 64];
            let n = easy_svc::startup::env(i, &mut buf);
            if n == 0 { break; }
            if let Some(rest) = buf[..n].strip_prefix(b"DISPLAY_GEO=") {
                let mut vals = [0u32; 3];
                let mut vi = 0usize;
                let mut cur = 0u32; let mut any = false;
                for &c in rest {
                    if c.is_ascii_digit() { cur = cur * 10 + (c - b'0') as u32; any = true; }
                    else if c == b':' && vi < 2 { vals[vi] = cur; vi += 1; cur = 0; any = false; }
                }
                if vi < 3 { vals[vi] = cur; }
                if vals[0] != 0 && vals[1] != 0 { w = vals[0]; h = vals[1]; }
                let _ = any;
                break;
            }
        }
        if w == 0 || h == 0 {
            let (mut dx, mut dy, mut dw, mut dh) = (0u32, 0u32, 0u32, 0u32);
            if virtio_core::gpu_dev::virtio_gpu_display_info(&mut dx, &mut dy, &mut dw, &mut dh) == 0
                && dw > 0 && dh > 0 { w = dw; h = dh; }
        }
        if w == 0 || h == 0 { w = 1024; h = 768; }
        let frc = virtio_core::gpu_dev::virtio_gpu_framebuffer_init(w, h);
        if frc != 0 {
            e::console_write(b"[virtio-gpud] framebuffer init failed\n"); e::exit(1);
        }
        e::console_write(b"[virtio-gpud] scanout ");
        let mut b = [0u8; 12];
        let mut n = 0usize;
        let mut v = w as u64;
        let mut d = [0u8; 10]; let mut dn = 0usize;
        if v == 0 { d[0] = b'0'; dn = 1; }
        while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; }
        while dn > 0 { dn -= 1; b[n] = d[dn]; n += 1; }
        b[n] = b'x'; n += 1;
        v = h as u64; dn = 0;
        if v == 0 { d[0] = b'0'; dn = 1; }
        while v > 0 { d[dn] = b'0' + (v % 10) as u8; dn += 1; v /= 10; }
        while dn > 0 { dn -= 1; b[n] = d[dn]; n += 1; }
        e::console_write(&b[..n]);
        e::console_write(b"\n");
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-gpud] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, GpuSrv)
}

e::easy_entry!(main);
