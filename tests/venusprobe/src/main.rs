//! venusprobe — QEMU `virtio-gpu-gl-pci,venus=on,blob=on,hostmem=...` probe.
//!
//! Boots the real kernel + init + platformd + consoled + timerd + virtio-gpud
//! + venusprobe on q35 with `-device virtio-gpu-gl-pci,venus=on,blob=on,
//! hostmem=32768 -display egl-headless,gl=on` and asserts the Venus (Vulkan)
//! path end to end:
//!   * virtio-gpud negotiated VIRTIO_GPU_F_VIRGL + RESOURCE_BLOB +
//!     CONTEXT_INIT and mapped the hostmem BAR4 (`OP_CAPS`);
//!   * the device advertises the Venus capset (id 4) via GET_CAPSET_INFO;
//!   * `CTX_CREATE` with context_init = VENUS(4) creates a Venus context;
//!   * a HOST3D mappable blob is created and mapped into the hostmem BAR4
//!     (MAP_BLOB), and a command stream is written through the BAR;
//!   * zero-copy: the probe takes the BAR4 Frame cap from the driver
//!     (`OP_3D_BLOB_BAR`), maps the BAR page into its own VSpace and reads
//!     the host replies directly from the BAR window (no blob_read copy);
//!   * a Venus command stream (vkEnumerateInstanceVersion, vkCreateInstance,
//!     vkEnumeratePhysicalDevices) is executed through
//!     vkSetReplyCommandStreamMESA + vkExecuteCommandStreamsMESA, the host
//!     Vulkan render server writes its replies into the blob, and the
//!     replies are read back through the BAR4 mapping:
//!       - Vulkan instance version >= 1.1,
//!       - vkCreateInstance returns VK_SUCCESS with the instance id,
//!       - vkEnumeratePhysicalDevices returns at least one device.
//!
//! Prints `VENUS_OK` on success.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::gpu::{self, GpuClient};
use easy_svc::startup;

// Venus protocol command types (vn_protocol_renderer_defines.h).
const CMD_ENUMERATE_INSTANCE_VERSION: u32 = 137;
const CMD_CREATE_INSTANCE: u32 = 0;
const CMD_ENUMERATE_PHYSICAL_DEVICES: u32 = 2;
const CMD_SET_REPLY_COMMAND_STREAM: u32 = 178;
const CMD_EXECUTE_COMMAND_STREAMS: u32 = 180;
const COMMAND_GENERATE_REPLY: u32 = 1;

/// Blob layout: [0..2048) reply stream, [2048..) command stream.
const BLOB_SIZE: usize = 8192;
const REPLY_OFF: u64 = 0;
const REPLY_LEN: usize = 2048;
const CMD_OFF: u64 = 2048;

fn fail(what: &[u8]) -> ! {
    e::console_write(b"[venusprobe] FAIL ");
    e::console_write(what);
    e::console_write(b"\nVENUS_FAIL\n");
    e::exit(1)
}

fn put_num(mut v: u64) {
    let mut b = [0u8; 20];
    let mut n = 0usize;
    if v == 0 { b[0] = b'0'; n = 1; }
    while v > 0 { b[n] = b'0' + (v % 10) as u8; n += 1; v /= 10; }
    while n > 0 { n -= 1; e::console_put(b[n]); }
}

struct W<'a> { b: &'a mut [u8], p: usize }
impl<'a> W<'a> {
    fn new(b: &'a mut [u8]) -> Self { W { b, p: 0 } }
    fn u32(&mut self, v: u32) { self.b[self.p..self.p + 4].copy_from_slice(&v.to_le_bytes()); self.p += 4; }
    fn i32(&mut self, v: i32) { self.u32(v as u32); }
    fn u64(&mut self, v: u64) { self.b[self.p..self.p + 8].copy_from_slice(&v.to_le_bytes()); self.p += 8; }
    fn bytes(&mut self, d: &[u8]) {
        self.b[self.p..self.p + d.len()].copy_from_slice(d);
        self.p += d.len();
    }
    fn cmd(&mut self, ty: u32, flags: u32) { self.u32(ty); self.u32(flags); }
    /// Vulkan C string on the wire: u64 len (including NUL) + padded bytes.
    fn vk_str_simple(&mut self, s: &[u8]) {
        let len = s.len() + 1;
        self.u64(len as u64);
        self.bytes(s);
        self.b[self.p] = 0; // NUL terminator (counted in len)
        self.p += 1;
        let pad = (4 - (len % 4)) % 4;
        for _ in 0..pad { self.b[self.p] = 0; self.p += 1; }
    }
}

/// Build the inner Venus command stream (the commands to execute).
///
/// Encoding notes (vn_protocol_renderer_types.h): every pointer on the wire
/// is a "simple pointer" = u64 array size (0 = NULL, 1 = non-NULL), and every
/// Vulkan string is a u64 byte length (including NUL) followed by the
/// NUL-padded bytes; `pNext` chains are a simple pointer to the next struct
/// (0 = end).
fn build_venus_cmds(buf: &mut [u8]) -> usize {
    let mut w = W::new(buf);

    // vkEnumerateInstanceVersion(pApiVersion): out pointer.
    w.cmd(CMD_ENUMERATE_INSTANCE_VERSION, COMMAND_GENERATE_REPLY);
    w.u64(1); // pApiVersion != NULL

    // vkCreateInstance(pCreateInfo, pAllocator, pInstance)
    w.cmd(CMD_CREATE_INSTANCE, COMMAND_GENERATE_REPLY);
    w.u64(1); // pCreateInfo
    w.i32(1); // VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO
    w.u64(0); // pNext
    w.u32(0); // flags
    w.u64(1); // pApplicationInfo
    w.i32(0); // VK_STRUCTURE_TYPE_APPLICATION_INFO
    w.u64(0); // pNext
    w.vk_str_simple(b"easyos"); // pApplicationName
    w.u32(0); // applicationVersion
    w.vk_str_simple(b"easyos"); // pEngineName
    w.u32(0); // engineVersion
    w.u32(0x0040_1000); // apiVersion = VK_API_VERSION_1_1
    w.u32(0); // enabledLayerCount
    w.u64(0); // ppEnabledLayerNames (array size 0)
    w.u32(0); // enabledExtensionCount
    w.u64(0); // ppEnabledExtensionNames (array size 0)
    w.u64(0); // pAllocator
    w.u64(1); // pInstance != NULL
    w.u64(1); // instance object id

    // vkEnumeratePhysicalDevices(instance, pCount, pDevices)
    w.cmd(CMD_ENUMERATE_PHYSICAL_DEVICES, COMMAND_GENERATE_REPLY);
    w.u64(1); // instance id
    w.u64(1); // pPhysicalDeviceCount != NULL
    w.u32(8); // initial capacity
    w.u64(0); // pPhysicalDevices = NULL (query count only)

    w.p
}

fn main() -> ! {
    unsafe {
        // Startup caps: [0] own ep, [1] own reply, [2] IF_DISPLAY, [3] RAM untyped.
        let gslot = startup::cap_slot(2).unwrap_or(0);
        if gslot == 0 { fail(b"missing IF_DISPLAY cap"); }
        let gpu = match GpuClient::from_slot(gslot) {
            Ok(g) => g,
            Err(_) => fail(b"GpuClient::from_slot"),
        };
        let caps = match gpu.caps() { Ok(c) => c, Err(_) => fail(b"OP_CAPS") };
        e::console_write(b"[venusprobe] caps=0x"); put_num(caps);
        e::console_write(b" virgl="); put_num(if caps & gpu::CAP_VIRGL != 0 { 1 } else { 0 });
        e::console_write(b" blob="); put_num(if caps & gpu::CAP_BLOB != 0 { 1 } else { 0 });
        e::console_write(b" context_init="); put_num(if caps & gpu::CAP_CONTEXT_INIT != 0 { 1 } else { 0 });
        e::console_write(b" hostmem="); put_num(if caps & gpu::CAP_HOSTMEM != 0 { 1 } else { 0 });
        e::console_write(b"\n");
        if caps & gpu::CAP_VIRGL == 0 { fail(b"VIRTIO_GPU_F_VIRGL not negotiated"); }
        if caps & gpu::CAP_BLOB == 0 { fail(b"VIRTIO_GPU_F_RESOURCE_BLOB not negotiated"); }
        if caps & gpu::CAP_CONTEXT_INIT == 0 { fail(b"VIRTIO_GPU_F_CONTEXT_INIT not negotiated"); }
        if caps & gpu::CAP_HOSTMEM == 0 { fail(b"hostmem BAR not mapped"); }

        // The Venus capset (id 4) must be advertised.
        let (vid, vver, vsize) = match gpu.capset_find(gpu::CAPSET_VENUS) {
            Ok(v) => v,
            Err(_) => fail(b"OP_3D_CAPSET_FIND"),
        };
        if vid != gpu::CAPSET_VENUS || vsize == 0 { fail(b"no Venus capset"); }
        e::console_write(b"[venusprobe] venus capset id="); put_num(vid as u64);
        e::console_write(b" ver="); put_num(vver as u64);
        e::console_write(b" size="); put_num(vsize as u64);
        e::console_write(b"\n");

        // Probe's own RAM untyped: command Frame + readback Frame.
        let ut_slot = startup::cap_slot(3).unwrap_or(0);
        if ut_slot == 0 { fail(b"missing RAM untyped cap"); }
        let cmd_frame = match easy_svc::caps::create_frame() { Ok(f) => f, Err(_) => fail(b"retype cmd Frame") };
        let rd_frame = match easy_svc::caps::create_frame() { Ok(f) => f, Err(_) => fail(b"retype readback Frame") };
        let cmd_va = 0x3D_C800_0000u64;
        let rd_va = 0x3D_C810_0000u64;
        if easy_svc::caps::frame_map(cmd_frame, e::SELF_VSPACE, cmd_va, e::CAP_READ_WRITE, 0).is_err() {
            fail(b"map cmd Frame");
        }
        if easy_svc::caps::frame_map(rd_frame, e::SELF_VSPACE, rd_va, e::CAP_READ_WRITE, 0).is_err() {
            fail(b"map readback Frame");
        }
        let cmd_handle = match easyrt::safe::Frame::from_slot_borrowed(cmd_frame) {
            Ok(f) => f, Err(_) => fail(b"cmd Frame handle"),
        };
        let rd_handle = match easyrt::safe::Frame::from_slot_borrowed(rd_frame) {
            Ok(f) => f, Err(_) => fail(b"readback Frame handle"),
        };

        // Venus context via context_init = CAPSET_VENUS.
        if gpu.ctx_create(gpu::CAPSET_VENUS).is_err() { fail(b"OP_3D_CTX_CREATE(VENUS)"); }
        e::console_write(b"[venusprobe] venus context created\n");

        // HOST3D mappable blob + map into the hostmem BAR window.
        let rid = match gpu.blob_create(BLOB_SIZE as u32) {
            Ok(r) => r,
            Err(_) => fail(b"OP_3D_BLOB_CREATE"),
        };
        let map_info = match gpu.blob_map(rid, 0) {
            Ok(m) => m,
            Err(_) => fail(b"OP_3D_BLOB_MAP"),
        };
        e::console_write(b"[venusprobe] blob rid="); put_num(rid as u64);
        e::console_write(b" map_info="); put_num(map_info as u64);
        e::console_write(b"\n");

        // Inner Venus command stream -> write into the blob at CMD_OFF.
        let cmd_slice = core::slice::from_raw_parts_mut(cmd_va as *mut u8, 4096);
        let ilen = build_venus_cmds(cmd_slice);
        if gpu.blob_write(rid, CMD_OFF, &cmd_handle, ilen as u64).is_err() {
            fail(b"OP_3D_BLOB_WRITE(inner)");
        }

        // Zero-copy BAR access: take the BAR4 page Frame cap from the driver
        // and map it into our VSpace. The blob window is at offset 0 of the
        // BAR, so replies can be read in place (no OP_3D_BLOB_READ copy).
        let (bar_pages, bar_frame) = match gpu.blob_bar_page(0) {
            Ok(v) => v,
            Err(_) => fail(b"OP_3D_BLOB_BAR"),
        };
        e::console_write(b"[venusprobe] bar pages="); put_num(bar_pages);
        e::console_write(b"\n");
        let bar_va = 0x3D_C900_0000u64;
        let bar_slot = bar_frame.into_raw();
        if easy_svc::caps::frame_map(bar_slot, e::SELF_VSPACE, bar_va, e::CAP_READ_WRITE, 0).is_err() {
            fail(b"map BAR page");
        }

        // Outer stream 1: vkSetReplyCommandStreamMESA -> reply area in the blob.
        let outer = core::slice::from_raw_parts_mut(cmd_va as *mut u8, 4096);
        let mut w = W::new(outer);
        w.cmd(CMD_SET_REPLY_COMMAND_STREAM, 0);
        w.u64(1); // pStream
        w.u32(rid); // resourceId
        w.u64(REPLY_OFF);
        w.u64(REPLY_LEN as u64);
        let n1 = w.p;
        if gpu.res_submit(rid, &cmd_handle, n1 as u64).is_err() { fail(b"SUBMIT(set_reply)"); }

        // Outer stream 2: vkExecuteCommandStreamsMESA -> execute the inner stream.
        let mut w = W::new(outer);
        w.cmd(CMD_EXECUTE_COMMAND_STREAMS, 0);
        w.u32(1); // streamCount
        w.u64(1); // array size
        w.u32(rid); // stream[0].resourceId
        w.u64(CMD_OFF);
        w.u64(ilen as u64);
        w.u64(0); // pReplyPositions = NULL (array size 0)
        w.u32(0); // dependencyCount
        w.u64(0); // pDependencies = NULL (array size 0)
        w.u32(0); // flags
        let n2 = w.p;
        if gpu.res_submit(rid, &cmd_handle, n2 as u64).is_err() { fail(b"SUBMIT(execute)"); }
        e::console_write(b"[venusprobe] venus streams submitted\n");

        // Poll the reply stream through the BAR4 mapping until the three
        // replies are present (the host render server runs asynchronously).
        // Zero-copy: read the BAR window directly, no blob_read copy.
        let rd = core::slice::from_raw_parts_mut(bar_va as *mut u8, 4096);
        let mut ok = false;
        for _ in 0..2000u32 {
            let ty0 = u32::from_le_bytes([rd[0], rd[1], rd[2], rd[3]]);
            let ty1 = u32::from_le_bytes([rd[20], rd[21], rd[22], rd[23]]);
            let ty2 = u32::from_le_bytes([rd[44], rd[45], rd[46], rd[47]]);
            if ty0 == CMD_ENUMERATE_INSTANCE_VERSION && ty1 == CMD_CREATE_INSTANCE
                && ty2 == CMD_ENUMERATE_PHYSICAL_DEVICES {
                ok = true;
                break;
            }
            for _ in 0..2000 { e::yield_now(); }
        }
        if !ok { fail(b"venus replies not written to reply stream"); }

        let ret0 = i32::from_le_bytes([rd[4], rd[5], rd[6], rd[7]]);
        let ver = u32::from_le_bytes([rd[16], rd[17], rd[18], rd[19]]);
        let ret1 = i32::from_le_bytes([rd[24], rd[25], rd[26], rd[27]]);
        let ptr1 = u64::from_le_bytes([rd[28], rd[29], rd[30], rd[31], rd[32], rd[33], rd[34], rd[35]]);
        let inst = u64::from_le_bytes([rd[36], rd[37], rd[38], rd[39], rd[40], rd[41], rd[42], rd[43]]);
        let ret2 = i32::from_le_bytes([rd[48], rd[49], rd[50], rd[51]]);
        let count = u32::from_le_bytes([rd[60], rd[61], rd[62], rd[63]]);
        e::console_write(b"[venusprobe] instance version=0x"); put_num(ver as u64);
        e::console_write(b" create_ret="); put_num(ret1 as i64 as u64);
        e::console_write(b" instance="); put_num(inst);
        e::console_write(b" enumerate_ret="); put_num(ret2 as i64 as u64);
        e::console_write(b" physical_devices="); put_num(count as u64);
        e::console_write(b"\n");
        if ret0 != 0 { fail(b"vkEnumerateInstanceVersion failed"); }
        if (ver >> 22) < 1 || ((ver >> 12) & 0x3ff) < 1 { fail(b"Vulkan instance version < 1.1"); }
        if ret1 != 0 || ptr1 != 1 || inst != 1 { fail(b"vkCreateInstance failed"); }
        if ret2 != 0 || count == 0 { fail(b"vkEnumeratePhysicalDevices found no device"); }

        // Verify the copy path still works on the same blob window (reads the
        // same bytes via OP_3D_BLOB_READ into rd_va).
        let rd_copy = core::slice::from_raw_parts_mut(rd_va as *mut u8, 4096);
        if gpu.blob_read(rid, REPLY_OFF, &rd_handle, 64).is_err() { fail(b"OP_3D_BLOB_READ(reply)"); }
        if rd_copy[..64] != rd[..64] { fail(b"BAR readback mismatch"); }
        let _ = e::frame_unmap(bar_slot);
        let _ = e::cnode_delete(bar_slot, e::ROOT_DEPTH as u64);

        // Unmap + unref the blob (exercises RESOURCE_UNMAP_BLOB).
        if gpu.blob_unmap(rid).is_err() { fail(b"OP_3D_BLOB_UNMAP"); }
        if gpu.res_unref(rid).is_err() { fail(b"OP_3D_RES_UNREF"); }

        e::console_write(b"[venusprobe] venus roundtrip ok\n");
        e::console_write(b"VENUS_OK\n");
    }
    loop { unsafe { e::yield_now(); } }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[venusprobe] panic\nVENUS_FAIL\n");
    e::exit(127)
}
