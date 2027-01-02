//! virtio-gpud — ring-3 virtio-gpu server (2D scanout + 3D VIRGL).
//!
//! The control queue is driven by the local `gpu` module (see `gpu.rs`),
//! which negotiates `VIRTIO_GPU_F_VIRGL` when the device offers it
//! (QEMU `virtio-gpu-gl-pci` with `-display egl-headless,gl=on`) and exposes
//! both the 2D scanout framebuffer and the 3D virgl context/resources:
//!
//!   2D (existing):
//!     OP_INFO (0x20): -> width | height<<16
//!     OP_FB   (0x21): extra cap 0 = caller framebuffer frame VA -> 0
//!     OP_FLUSH(0x22): -> 0
//!     OP_PRESENT_FRAME(0x23): extra cap 0 = source Frame, word0 = dst offset,
//!                             word1 = src offset, word2 = len -> 0
//!   3D (VIRGL):
//!     OP_CAPS (0x24): -> features | (has_virgl << 63)
//!     OP_3D_CTX_CREATE (0x25): -> 0
//!     OP_3D_RES_CREATE (0x26): word0 = w | h<<16, word1 = format, word2 = bind -> rid
//!     OP_3D_RES_ATTACH (0x27): word0 = rid -> 0
//!     OP_3D_SUBMIT (0x28): word0 = rid, word1 = len, extra cap 0 = Frame with
//!                          the virgl command stream -> 0
//!     OP_3D_TRANSFER_TO_HOST (0x29): word0 = rid, word1 = offset -> 0
//!     OP_3D_TRANSFER_FROM_HOST (0x2A): word0 = rid, word1 = offset -> 0
//!     OP_3D_RES_READ (0x2B): word0 = rid, word1 = offset, word2 = len,
//!                            extra cap 0 = Frame -> copies backing -> Frame
//!     OP_3D_RES_WRITE (0x2C): word0 = rid, word1 = offset, word2 = len,
//!                             extra cap 0 = Frame -> copies Frame -> backing
//!     OP_3D_RES_UNREF (0x2D): word0 = rid -> 0
//!     OP_3D_CAPSET_INFO (0x2E): word0 = capset index -> capset_id | ver<<16 | size<<32
//!   3D Venus (Vulkan):
//!     OP_3D_CTX_CREATE word0 = capset id (0 = virgl, 4 = VENUS)
//!     OP_CAPS bits 62 = virgl, 61 = blob, 60 = context_init, 59 = hostmem BAR
//!     OP_3D_CAPSET_FIND (0x2F): word0 = capset id -> id | ver<<16 | size<<32 (0 = absent)
//!     OP_3D_BLOB_CREATE (0x30): word0 = size -> rid
//!     OP_3D_BLOB_MAP (0x31): word0 = rid, word1 = hostmem offset -> map_info
//!     OP_3D_BLOB_UNMAP (0x32): word0 = rid -> 0
//!     OP_3D_BLOB_WRITE (0x33): word0 = rid, word1 = off, word2 = len,
//!                              extra cap 0 = Frame -> 0
//!     OP_3D_BLOB_READ (0x34): word0 = rid, word1 = off, word2 = len,
//!                             extra cap 0 = Frame -> 0
//!     OP_3D_BLOB_BAR (0x35): word0 = BAR page index (0..count-1) ->
//!                            reply word = BAR page count, extra cap 0 =
//!                            4 KiB Frame cap of that hostmem BAR page
//!                            (zero-copy: the client maps the BAR page and
//!                            accesses blob windows directly)
//!
//! Startup: reads `DISPLAY_GEO=<w>:<h>:<bpp>` from the startup env (set by
//! `virtio-gpud/service.ncl`, matching displayd's geometry) and creates a 2D
//! scanout resource. Without a geometry it queries the device's preferred
//! mode, defaulting to 1024x768.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod gpu;
mod service;

use easyrt as e;
use easy_svc::{session, Request, Server};

const OP_INFO: u32 = 0x20;
const OP_FB: u32 = 0x21;
const OP_FLUSH: u32 = 0x22;
const OP_PRESENT_FRAME: u32 = 0x23;
const OP_CAPS: u32 = 0x24;
const OP_3D_CTX_CREATE: u32 = 0x25;
const OP_3D_RES_CREATE: u32 = 0x26;
const OP_3D_RES_ATTACH: u32 = 0x27;
const OP_3D_SUBMIT: u32 = 0x28;
const OP_3D_TRANSFER_TO_HOST: u32 = 0x29;
const OP_3D_TRANSFER_FROM_HOST: u32 = 0x2A;
const OP_3D_RES_READ: u32 = 0x2B;
const OP_3D_RES_WRITE: u32 = 0x2C;
const OP_3D_RES_UNREF: u32 = 0x2D;
const OP_3D_CAPSET_INFO: u32 = 0x2E;
const OP_3D_CAPSET_FIND: u32 = 0x2F;
const OP_3D_BLOB_CREATE: u32 = 0x30;
const OP_3D_BLOB_MAP: u32 = 0x31;
const OP_3D_BLOB_UNMAP: u32 = 0x32;
const OP_3D_BLOB_WRITE: u32 = 0x33;
const OP_3D_BLOB_READ: u32 = 0x34;
const OP_3D_BLOB_BAR: u32 = 0x35;

struct GpuSrv;

impl Server for GpuSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_INFO => {
                    let w = gpu::width();
                    let h = gpu::height();
                    Ok((w as u64) | ((h as u64) << 16))
                }
                OP_FLUSH => {
                    let rc = gpu::flush();
                    if rc >= 0 { Ok(0) } else { Err(easy_svc::errno::EIO) }
                }
                OP_PRESENT_FRAME => {
                    let dst_off = req.word(0) as usize;
                    let src_off = req.word(1) as usize;
                    let len = req.word(2) as usize;
                    let src = gpu::framebuffer();
                    let w = gpu::width() as usize;
                    let h = gpu::height() as usize;
                    let stride = gpu::stride() as usize;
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
                    let src = gpu::framebuffer();
                    let w = gpu::width() as usize;
                    let h = gpu::height() as usize;
                    let stride = gpu::stride() as usize;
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
                OP_CAPS => {
                    // Session replies carry a 63-bit value (bit 63 = error),
                    // so the caps word packs the feature bits below bit 63 and
                    // the 3D capability flags in bits 59..62.
                    let f = gpu::features() & !(0xf << 59);
                    let mut v = 0u64;
                    if gpu::has_virgl() { v |= 1u64 << 62; }
                    if gpu::has_blob() { v |= 1u64 << 61; }
                    if gpu::has_context_init() { v |= 1u64 << 60; }
                    if gpu::has_hostmem() { v |= 1u64 << 59; }
                    Ok(f | v)
                }
                OP_3D_CTX_CREATE => {
                    let rc = gpu::ctx_create(req.word(0) as u32);
                    if rc == 0 { Ok(0) } else { Err(easy_svc::errno::EIO) }
                }
                OP_3D_RES_CREATE => {
                    let w = (req.word(0) & 0xffff) as u32;
                    let h = ((req.word(0) >> 16) & 0xffff) as u32;
                    let format = req.word(1) as u32;
                    let bind = req.word(2) as u32;
                    match gpu::res_create_3d(w, h, format, bind) {
                        Ok(rid) => Ok(rid as u64),
                        Err(e) => Err(match e {
                            -95 => easy_svc::errno::ENOSYS,
                            -28 => easy_svc::errno::ENOSPC,
                            -22 => easy_svc::errno::EINVAL,
                            _ => easy_svc::errno::EIO,
                        }),
                    }
                }
                OP_3D_RES_ATTACH => {
                    let rc = gpu::res_attach_ctx(req.word(0) as u32);
                    if rc >= 0 { Ok(0) } else { Err(easy_svc::errno::EINVAL) }
                }
                OP_3D_SUBMIT => {
                    let rid = req.word(0) as u32;
                    let len = req.word(1) as usize;
                    if len == 0 || len > 1 << 20 { Err(easy_svc::errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, false, |va| {
                            let cmd = core::slice::from_raw_parts(va, len);
                            gpu::res_submit_3d(rid, cmd)
                        }) {
                            Some(r) if r >= 0 => Ok(0),
                            Some(_) => Err(easy_svc::errno::EIO),
                            None => Err(easy_svc::errno::EINVAL),
                        }
                    }
                }
                OP_3D_TRANSFER_TO_HOST => {
                    let rc = gpu::res_transfer_to_host(req.word(0) as u32, req.word(1));
                    if rc >= 0 { Ok(0) } else { Err(easy_svc::errno::EINVAL) }
                }
                OP_3D_TRANSFER_FROM_HOST => {
                    let rc = gpu::res_transfer_from_host(req.word(0) as u32, req.word(1));
                    if rc >= 0 { Ok(0) } else { Err(easy_svc::errno::EINVAL) }
                }
                OP_3D_RES_READ => {
                    let rid = req.word(0) as u32;
                    let off = req.word(1) as usize;
                    let len = req.word(2) as usize;
                    let src = gpu::res_backing(rid);
                    let total = gpu::res_size(rid);
                    if src.is_null() || off > total || len > total - off {
                        Err(easy_svc::errno::EINVAL)
                    } else {
                        match easy_svc::ipc::with_recv_frame(&req, true, |va| {
                            for i in 0..len { *va.add(i) = *src.add(off + i); }
                        }) {
                            Some(()) => Ok(0),
                            None => Err(easy_svc::errno::EINVAL),
                        }
                    }
                }
                OP_3D_RES_WRITE => {
                    let rid = req.word(0) as u32;
                    let off = req.word(1) as usize;
                    let len = req.word(2) as usize;
                    let dst = gpu::res_backing(rid);
                    let total = gpu::res_size(rid);
                    if dst.is_null() || off > total || len > total - off {
                        Err(easy_svc::errno::EINVAL)
                    } else {
                        match easy_svc::ipc::with_recv_frame(&req, false, |va| {
                            for i in 0..len { *dst.add(off + i) = *va.add(i); }
                        }) {
                            Some(()) => Ok(0),
                            None => Err(easy_svc::errno::EINVAL),
                        }
                    }
                }
                OP_3D_RES_UNREF => {
                    let rc = gpu::res_unref(req.word(0) as u32);
                    if rc >= 0 { Ok(0) } else { Err(easy_svc::errno::EINVAL) }
                }
                OP_3D_CAPSET_INFO => {
                    let (id, ver, size) = gpu::capset_info(req.word(0) as u32);
                    Ok(id as u64 | ((ver as u64) << 16) | ((size as u64) << 32))
                }
                OP_3D_CAPSET_FIND => {
                    let (id, ver, size) = gpu::find_capset(req.word(0) as u32);
                    Ok(id as u64 | ((ver as u64) << 16) | ((size as u64) << 32))
                }
                OP_3D_BLOB_CREATE => {
                    let size = req.word(0) as usize;
                    match gpu::res_create_blob(size) {
                        Ok(rid) => Ok(rid as u64),
                        Err(e) => Err(match e {
                            -95 => easy_svc::errno::ENOSYS,
                            -28 => easy_svc::errno::ENOSPC,
                            -22 => easy_svc::errno::EINVAL,
                            _ => easy_svc::errno::EIO,
                        }),
                    }
                }
                OP_3D_BLOB_MAP => {
                    let rc = gpu::res_map_blob(req.word(0) as u32, req.word(1));
                    if rc >= 0 { Ok(rc as u64) } else { Err(easy_svc::errno::EIO) }
                }
                OP_3D_BLOB_UNMAP => {
                    let rc = gpu::res_unmap_blob(req.word(0) as u32);
                    if rc >= 0 { Ok(0) } else { Err(easy_svc::errno::EINVAL) }
                }
                OP_3D_BLOB_WRITE => {
                    let rid = req.word(0) as u32;
                    let off = req.word(1) as usize;
                    let len = req.word(2) as usize;
                    if len == 0 || len > gpu::HOSTMEM_LEN { Err(easy_svc::errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, false, |va| {
                            let data = core::slice::from_raw_parts(va, len);
                            gpu::blob_write(rid, off, data)
                        }) {
                            Some(r) if r >= 0 => Ok(0),
                            Some(_) => Err(easy_svc::errno::EIO),
                            None => Err(easy_svc::errno::EINVAL),
                        }
                    }
                }
                OP_3D_BLOB_BAR => {
                    let idx = req.word(0) as usize;
                    let (start, cnt) = easy_virtio::bar_frame_range(4);
                    let frames = easy_virtio::bar_frames();
                    if cnt == 0 || idx >= cnt || start + idx >= frames.len() {
                        Err(easy_svc::errno::EINVAL)
                    } else {
                        let slot = frames[start + idx];
                        if slot == 0 { Err(easy_svc::errno::EINVAL) } else {
                            return session::Action::ReplyCaps(
                                session::Reply::ok(cnt as u64), [slot, 0, 0], 1);
                        }
                    }
                }
                OP_3D_BLOB_READ => {
                    let rid = req.word(0) as u32;
                    let off = req.word(1) as usize;
                    let len = req.word(2) as usize;
                    if len == 0 || len > gpu::HOSTMEM_LEN { Err(easy_svc::errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, true, |va| {
                            let data = core::slice::from_raw_parts_mut(va, len);
                            gpu::blob_read(rid, off, data)
                        }) {
                            Some(r) if r >= 0 => Ok(0),
                            Some(_) => Err(easy_svc::errno::EIO),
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
                if gpu::init_pci(easy_virtio::hal(), &bars) != 0 {
                    e::console_write(b"[virtio-gpud] init failed (pci)\n"); e::exit(1);
                }
            } else {
                e::console_write(b"[virtio-gpud] no mmio window\n"); e::exit(1);
            }
        } else if gpu::init_mmio(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-gpud] init failed\n"); e::exit(1);
        }
        if gpu::has_virgl() {
            e::console_write(b"[virtio-gpud] virgl 3D negotiated\n");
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
            if gpu::display_info(&mut dx, &mut dy, &mut dw, &mut dh) == 0
                && dw > 0 && dh > 0 { w = dw; h = dh; }
        }
        if w == 0 || h == 0 { w = 1024; h = 768; }
        let frc = gpu::framebuffer_init(w, h);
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
        let (ep, rep) = match easy_virtio::server_caps() {
            Some(v) => v,
            None => { e::console_write(b"[virtio-gpud] missing server caps\n"); e::exit(1); }
        };
        session::serve(ep, rep, GpuSrv)
    }
}

e::easy_entry!(main);
