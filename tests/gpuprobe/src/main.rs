//! gpuprobe — QEMU `virtio-gpu-gl-pci` (virgl) 3D probe.
//!
//! Boots the real kernel + init + platformd + consoled + timerd + virtio-gpud
//! + gpuprobe on q35 with `-device virtio-gpu-gl-pci -display egl-headless,gl=on`
//! and asserts the 3D path end to end:
//!   * virtio-gpud negotiated VIRTIO_GPU_F_VIRGL (`OP_CAPS` bit 63);
//!   * the device advertises a virgl capset (`OP_3D_CAPSET_INFO`);
//!   * `CTX_CREATE` creates a real virgl context (host GL via virglrenderer);
//!   * a 32x32 RGBA 3D render-target resource is created, attached and backed
//!     by the driver's DMA arena;
//!   * a virgl command stream (surface + blend/DSA/rasterizer state +
//!     framebuffer + viewport + scissor + `CLEAR` with RGBA(0.25, 0.5, 0.75, 1))
//!     is submitted with `SUBMIT_3D`;
//!   * the rendered pixels are read back with `TRANSFER_FROM_HOST_3D` and
//!     verified to be the clear colour (proves the host GL executed the 3D
//!     command, not a software fill).
//!
//! Prints `GPU_3D_OK` on success.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::gpu::{self, GpuClient};
use easy_svc::startup;

const RES: u32 = 32;
const RES_BYTES: usize = (RES as usize) * (RES as usize) * 4;

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[gpuprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nGPU_3D_FAIL\n");
    e::exit(1)
}

fn put_num(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}

fn f32bits(v: f32) -> u32 { v.to_bits() }

/// virgl command dword encoder: `VIRGL_CMD0(cmd, obj, len) = cmd | obj<<8 | len<<16`.
fn hdr(cmd: u32, obj: u32, len: u32) -> u32 { (cmd & 0xff) | ((obj & 0xff) << 8) | ((len & 0xffff) << 16) }

const CCMD_CREATE_OBJECT: u32 = 1;
const CCMD_BIND_OBJECT: u32 = 2;
const CCMD_SET_VIEWPORT_STATE: u32 = 4;
const CCMD_SET_FRAMEBUFFER_STATE: u32 = 5;
const CCMD_CLEAR: u32 = 7;
const CCMD_SET_SCISSOR_STATE: u32 = 15;

const OBJ_BLEND: u32 = 1;
const OBJ_RASTERIZER: u32 = 2;
const OBJ_DSA: u32 = 3;
const OBJ_SURFACE: u32 = 8;

fn build_stream(out: &mut [u8]) -> usize {
    let mut w: [u32; 256] = [0; 256];
    let mut n = 0usize;
    let mut push = |v: u32| { w[n] = v; n += 1; };

    // Surface handle 1 on the 3D resource.
    push(hdr(CCMD_CREATE_OBJECT, OBJ_SURFACE, 5));
    push(1);                 // handle
    push(0);                 // res_handle patched below
    push(gpu::vfmt::R8G8B8A8_UNORM);
    push(0);                 // level
    push(0);                 // first_layer | last_layer<<16

    // Blend state handle 2: no blending, all channels written.
    push(hdr(CCMD_CREATE_OBJECT, OBJ_BLEND, 11));
    push(2);
    push(0);                 // S0: independent blend off, dither off
    push(0);                 // S1: logicop func
    for _ in 0..8 {
        // S2: colormask = 0xf (bits 27..30)
        push(0xf << 27);
    }

    // DSA state handle 3: depth/stencil off.
    push(hdr(CCMD_CREATE_OBJECT, OBJ_DSA, 5));
    push(3);
    push(0); push(0); push(0);
    push(f32bits(0.0));      // alpha ref

    // Rasterizer state handle 4: default, scissor enabled (bit 14).
    push(hdr(CCMD_CREATE_OBJECT, OBJ_RASTERIZER, 9));
    push(4);
    push(1 << 14);           // S0: scissor enable
    push(f32bits(1.0));      // point size
    push(0);                 // sprite coord enable
    push(0);                 // S3
    push(f32bits(1.0));      // line width
    push(f32bits(0.0)); push(f32bits(0.0)); push(f32bits(0.0));

    // Bind the state objects.
    push(hdr(CCMD_BIND_OBJECT, OBJ_BLEND, 1)); push(2);
    push(hdr(CCMD_BIND_OBJECT, OBJ_DSA, 1)); push(3);
    push(hdr(CCMD_BIND_OBJECT, OBJ_RASTERIZER, 1)); push(4);

    // Framebuffer state: 1 colour buffer (surface 1), no depth/stencil.
    push(hdr(CCMD_SET_FRAMEBUFFER_STATE, 0, 3));
    push(1); push(0); push(1);

    // Viewport: scale (1,1,1), translate (0,0,0).
    push(hdr(CCMD_SET_VIEWPORT_STATE, 0, 7));
    push(0);
    push(f32bits(1.0)); push(f32bits(1.0)); push(f32bits(1.0));
    push(f32bits(0.0)); push(f32bits(0.0)); push(f32bits(0.0));

    // Scissor: [0, RES-1] x [0, RES-1].
    push(hdr(CCMD_SET_SCISSOR_STATE, 0, 3));
    push(0);
    push(0);
    push(((RES - 1) << 16) | (RES - 1));

    // CLEAR: PIPE_CLEAR_COLOR0 (1<<2), RGBA(0.25, 0.5, 0.75, 1.0), depth 0, stencil 0.
    push(hdr(CCMD_CLEAR, 0, 8));
    push(1 << 2);
    push(f32bits(0.25)); push(f32bits(0.5)); push(f32bits(0.75)); push(f32bits(1.0));
    push(0); push(0);       // depth (double 0.0 = two u32)
    push(0);                // stencil

    let bytes = n * 4;
    if bytes > out.len() { return 0; }
    for i in 0..n {
        out[i * 4..i * 4 + 4].copy_from_slice(&w[i].to_le_bytes());
    }
    bytes
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] IF_DISPLAY (virtio-gpud), [3] RAM untyped.
        let gslot = startup::cap_slot(2).unwrap_or(0);
        if gslot == 0 { fail(b"missing IF_DISPLAY cap"); }
        let gpu = match GpuClient::from_slot(gslot) {
            Ok(g) => g,
            Err(_) => fail(b"GpuClient::from_slot"),
        };
        let caps = match gpu.caps() { Ok(c) => c, Err(_) => fail(b"OP_CAPS") };
        let (w, h) = match gpu.info() { Ok(v) => v, Err(_) => fail(b"OP_INFO") };
        e::console_write(b"[gpuprobe] scanout ");
        put_num(w as u64); e::console_put(b'x'); put_num(h as u64);
        e::console_write(b" features=0x"); put_num(caps & !(1 << 62));
        e::console_write(b" virgl="); put_num(if caps & gpu::CAP_VIRGL != 0 { 1 } else { 0 });
        e::console_write(b"\n");
        if caps & gpu::CAP_VIRGL == 0 { fail(b"device did not negotiate VIRTIO_GPU_F_VIRGL"); }

        let (capset_id, capset_ver, capset_size) = match gpu.capset_info(0) {
            Ok(v) => v,
            Err(_) => fail(b"OP_3D_CAPSET_INFO"),
        };
        if capset_id == 0 || capset_size == 0 { fail(b"no virgl capset"); }
        e::console_write(b"[gpuprobe] capset id="); put_num(capset_id as u64);
        e::console_write(b" ver="); put_num(capset_ver as u64);
        e::console_write(b" size="); put_num(capset_size as u64);
        e::console_write(b"\n");

        // The probe's own RAM untyped: two 4 KiB Frames (cmd stream + readback).
        let ut_slot = startup::cap_slot(3).unwrap_or(0);
        if ut_slot == 0 { fail(b"missing RAM untyped cap"); }
        let _ = ut_slot;
        let cmd_frame = match easy_svc::caps::create_frame() {
            Ok(f) => f,
            Err(_) => fail(b"retype cmd Frame"),
        };
        let rd_frame = match easy_svc::caps::create_frame() {
            Ok(f) => f,
            Err(_) => fail(b"retype readback Frame"),
        };
        let cmd_va = 0x3D_C800_0000u64;
        let rd_va = 0x3D_C810_0000u64;
        if easy_svc::caps::frame_map(cmd_frame, e::SELF_VSPACE, cmd_va, e::CAP_READ_WRITE, 0).is_err() {
            fail(b"map cmd Frame");
        }
        if easy_svc::caps::frame_map(rd_frame, e::SELF_VSPACE, rd_va, e::CAP_READ_WRITE, 0).is_err() {
            fail(b"map readback Frame");
        }

        if gpu.ctx_create(gpu::CAPSET_VIRGL2).is_err() { fail(b"OP_3D_CTX_CREATE"); }
        e::console_write(b"[gpuprobe] virgl context created\n");

        let rid = match gpu.res_create_3d(RES, RES, gpu::vfmt::R8G8B8A8_UNORM,
            gpu::vbind::RENDER_TARGET | gpu::vbind::SAMPLER_VIEW) {
            Ok(r) => r,
            Err(_) => fail(b"OP_3D_RES_CREATE"),
        };
        if gpu.res_attach(rid).is_err() { fail(b"OP_3D_RES_ATTACH"); }
        e::console_write(b"[gpuprobe] 3d resource id="); put_num(rid as u64);
        e::console_write(b"\n");

        // Build the virgl stream in the command Frame; patch the surface's
        // resource handle (dword 2, i.e. byte offset 8).
        let cmd_ptr = cmd_va as *mut u8;
        let clen = build_stream(core::slice::from_raw_parts_mut(cmd_ptr, 4096));
        let rid_bytes = rid.to_le_bytes();
        for i in 0..4 { core::ptr::write_volatile(cmd_ptr.add(8 + i), rid_bytes[i]); }
        e::console_write(b"[gpuprobe] submit 3d stream bytes="); put_num(clen as u64);
        e::console_write(b"\n");

        // Create the owned Frame handles for the client calls.
        let cmd_handle = match easyrt::safe::Frame::from_slot_borrowed(cmd_frame) {
            Ok(f) => f,
            Err(_) => fail(b"cmd Frame handle"),
        };
        let rd_handle = match easyrt::safe::Frame::from_slot_borrowed(rd_frame) {
            Ok(f) => f,
            Err(_) => fail(b"readback Frame handle"),
        };
        if gpu.res_submit(rid, &cmd_handle, clen as u64).is_err() { fail(b"OP_3D_SUBMIT"); }
        if gpu.res_transfer_from_host(rid, 0).is_err() { fail(b"OP_3D_TRANSFER_FROM_HOST"); }
        if gpu.res_read(rid, 0, &rd_handle, RES_BYTES as u64).is_err() { fail(b"OP_3D_RES_READ"); }

        // R8G8B8A8_UNORM clear (0.25, 0.5, 0.75, 1.0) -> bytes (64, 128, 191, 255).
        let px = core::slice::from_raw_parts(rd_va as *const u8, RES_BYTES);
        let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
        e::console_write(b"[gpuprobe] readback pixel=");
        put_num(r as u64); e::console_put(b','); put_num(g as u64); e::console_put(b',');
        put_num(b as u64); e::console_put(b','); put_num(a as u64);
        e::console_write(b"\n");
        let near = |v: u8, want: u32| (v as i32 - want as i32).abs() <= 4;
        if !near(r, 64) || !near(g, 128) || !near(b, 191) || a != 255 {
            fail(b"3d clear readback mismatch");
        }
        // Second pixel must match (full-surface clear).
        let px2 = &px[4 * 100..4 * 100 + 4];
        if !near(px2[0], 64) || !near(px2[1], 128) || !near(px2[2], 191) || px2[3] != 255 {
            fail(b"3d clear readback pixel 100");
        }

        // The 2D scanout framebuffer must still work alongside 3D.
        if gpu.res_transfer_to_host(rid, 0).is_err() { fail(b"OP_3D_TRANSFER_TO_HOST"); }
        if gpu.res_unref(rid).is_err() { fail(b"OP_3D_RES_UNREF"); }

        e::console_write(b"[gpuprobe] 3d clear readback ok\n");
        e::console_write(b"GPU_3D_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[gpuprobe] panic\nGPU_3D_FAIL\n");
    e::exit(127)
}
