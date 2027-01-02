//! Unified virtio-gpu control-queue driver (2D scanout + 3D VIRGL).
//!
//! virtio-core's `gpu_dev` only implements the 2D protocol and never
//! negotiates `VIRTIO_GPU_F_VIRGL`, so a virtio-gpu-gl device (QEMU
//! `virtio-gpu-gl-pci` with `-display egl-headless,gl=on`) would stay in the
//! software-2D path. This module drives the virtio-gpu control queue itself
//! using virtio-core's transport / queue / HAL primitives and speaks both
//! the 2D commands (for the linear scanout framebuffer) and the 3D virgl
//! commands (`CTX_CREATE`, `RESOURCE_CREATE_3D`, `CTX_ATTACH_RESOURCE`,
//! `SUBMIT_3D`, `TRANSFER_TO_HOST_3D`, `TRANSFER_FROM_HOST_3D`, ...).
//!
//! The 2D path is identical to virtio-core's; the 3D path adds a virgl
//! context and virgl resources backed by our DMA arena, and lets a client
//! submit a virgl command stream (`SUBMIT_3D`) and read/write resource
//! backing memory (`TRANSFER_TO_HOST_3D` / `TRANSFER_FROM_HOST_3D`).
#![allow(dead_code)]

use core::sync::atomic::{AtomicBool, Ordering};
use virtio_core::features::*;
use virtio_core::gpu::{self, cmd, format, CmdBuf, DisplayMode, HDR_LEN, MAX_SCANOUTS, MEM_ENTRY_LEN};
use virtio_core::hal::{DmaBuf, Hal, HalTable};
use virtio_core::pci::{BarMap, VirtioPci};
use virtio_core::queue::{SplitQueue, DESC_F_NEXT, DESC_F_WRITE};
use virtio_core::serial_dev::HalPtr;
use virtio_core::transport::DevTransport;

/// `virtio_gpu_ctrl_hdr` is 24 bytes; the 3D command structs below append
/// fixed fields after it.
const CTRL_Q_SIZE: u16 = 64;
const RESP_BUF_LEN: usize = 64 + MAX_SCANOUTS * 24;
const CMD_BUF_LEN: usize = 256;

/// `VIRTIO_GPU_F_VIRGL` feature bit (virtio spec 5.7.2).
pub const F_VIRGL: u64 = 1 << 0;
/// `VIRTIO_GPU_F_RESOURCE_BLOB` (blob resources, needed for Venus).
pub const F_RESOURCE_BLOB: u64 = 1 << 3;
/// `VIRTIO_GPU_F_CONTEXT_INIT` (context_init / capsets in CTX_CREATE).
pub const F_CONTEXT_INIT: u64 = 1 << 4;

/// Host-memory BAR window size granted by init (8 x 4 KiB pages).
pub const HOSTMEM_LEN: usize = 32768;
/// `VIRTIO_GPU_BLOB_MEM_HOST3D` + `VIRTIO_GPU_BLOB_FLAG_USE_MAPPABLE`.
pub const BLOB_MEM_HOST3D: u32 = 2;
pub const BLOB_FLAG_USE_MAPPABLE: u32 = 1;

/// VIRTIO_GPU 3D control commands (virtio_gpu.h).
pub mod cmd3d {
    pub const CTX_CREATE: u32 = 0x0200;
    pub const CTX_DESTROY: u32 = 0x0201;
    pub const CTX_ATTACH_RESOURCE: u32 = 0x0202;
    pub const CTX_DETACH_RESOURCE: u32 = 0x0203;
    pub const RESOURCE_CREATE_3D: u32 = 0x0204;
    pub const TRANSFER_TO_HOST_3D: u32 = 0x0205;
    pub const TRANSFER_FROM_HOST_3D: u32 = 0x0206;
    pub const SUBMIT_3D: u32 = 0x0207;
    pub const RESOURCE_MAP_BLOB: u32 = 0x0208;
    pub const RESOURCE_UNMAP_BLOB: u32 = 0x0209;
    pub const GET_CAPSET_INFO: u32 = 0x0108;
    pub const GET_CAPSET: u32 = 0x0109;
    pub const RESOURCE_CREATE_BLOB: u32 = 0x010c;
}

/// `VIRTIO_GPU_RESP_OK_MAP_INFO`.
pub const RESP_OK_MAP_INFO: u32 = 0x1106;

/// VIRGL capset ids (virtio_gpu.h).
pub const CAPSET_VIRGL: u32 = 1;
pub const CAPSET_VIRGL2: u32 = 2;
/// Venus (Vulkan) capset id (virtio_gpu.h `VIRTIO_GPU_CAPSET_VENUS`).
pub const CAPSET_VENUS: u32 = 4;

/// virgl formats (virgl_hw.h).
pub mod vfmt {
    pub const B8G8R8A8_UNORM: u32 = 1;
    pub const B8G8R8X8_UNORM: u32 = 2;
    pub const R8G8B8A8_UNORM: u32 = 67;
    pub const R8G8B8X8_UNORM: u32 = 134;
}

/// virgl bind flags (virgl_hw.h).
pub mod vbind {
    pub const RENDER_TARGET: u32 = 1 << 1;
    pub const SAMPLER_VIEW: u32 = 1 << 3;
    pub const VERTEX_BUFFER: u32 = 1 << 4;
    pub const INDEX_BUFFER: u32 = 1 << 5;
    pub const CONSTANT_BUFFER: u32 = 1 << 6;
    pub const DISPLAY_TARGET: u32 = 1 << 7;
    pub const SCANOUT: u32 = 1 << 18;
}

/// A virgl resource tracked by the driver (handle == virtio resource id).
#[derive(Clone, Copy)]
pub struct Res3d {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub bind: u32,
    /// DMA backing (attached with RESOURCE_ATTACH_BACKING).
    pub backing: Option<DmaBuf>,
    /// Byte size of the backing allocation.
    pub size: usize,
    /// Blob resource (HOST3D, mapped into the hostmem BAR at `hm_off`).
    pub is_blob: bool,
    /// Offset of this blob inside the hostmem BAR window.
    pub hm_off: u64,
    /// True when the blob is currently mapped into the hostmem BAR.
    pub mapped: bool,
}

struct GpuState {
    hal: HalPtr,
    cfg: GpuTransportCfg,
    queue: Option<SplitQueue>,
    negotiated: u64,
    cmd_buf: Option<DmaBuf>,
    resp_buf: Option<DmaBuf>,
    fb: Option<DmaBuf>,
    width: u32,
    height: u32,
    stride: u32,
    resource_id: u32,
    scanout_id: u32,
    next_resource: u32,
    ready: bool,
    /// True when the device offers VIRTIO_GPU_F_VIRGL and we negotiated it.
    virgl: bool,
    /// The 3D context id (0 = none created).
    ctx_id: u32,
    /// Max number of capsets advertised by the device (GET_DISPLAY_INFO-less
    /// query: device config NUM_CAPSETS).
    next_ctx: u32,
    /// Fixed table of 3D resources (no heap).
    res: [Res3d; MAX_RES3D],
    /// `F_RESOURCE_BLOB` negotiated.
    blob: bool,
    /// `F_CONTEXT_INIT` negotiated.
    context_init: bool,
    /// The capset id of the context created by `ctx_create` (0 = none).
    ctx_capset: u32,
    /// Hostmem BAR (BAR4) base VA mapped into our VSpace, 0 when absent.
    hostmem: usize,
}

/// Maximum number of live 3D resources.
pub const MAX_RES3D: usize = 16;

#[derive(Clone, Copy)]
pub enum GpuTransportCfg {
    Mmio { base: usize },
    Pci { bars: BarMap },
}

static mut GPU: Option<GpuState> = None;
static IN_USE: AtomicBool = AtomicBool::new(false);

fn transport<'a>(hal: &'a HalPtr, cfg: &GpuTransportCfg) -> Option<DevTransport<'a>> {
    match *cfg {
        GpuTransportCfg::Mmio { base } => {
            Some(DevTransport::Mmio(unsafe { virtio_core::mmio::Mmio::probe(hal, base) }?))
        }
        GpuTransportCfg::Pci { bars } => {
            Some(DevTransport::Pci(unsafe { VirtioPci::probe(hal, bars) }?))
        }
    }
}

impl GpuState {
    fn init(&mut self) -> bool {
        // Negotiate VIRGL when the device offers it (virtio-gpu-gl); the 2D
        // features stay negotiated either way.
        let wanted = VERSION_1 | RING_INDIRECT_DESC | RING_EVENT_IDX | EVIO_ALL
            | F_VIRGL | F_RESOURCE_BLOB | F_CONTEXT_INIT;
        let negotiated = {
            let t = match transport(&self.hal, &self.cfg) {
                Some(t) => t,
                None => return false,
            };
            if t.device_id() != virtio_core::device_id::GPU {
                return false;
            }
            match t.init(wanted) {
                Some(f) => f,
                None => return false,
            }
        };
        self.negotiated = negotiated;
        self.virgl = negotiated & F_VIRGL != 0;
        self.blob = negotiated & F_RESOURCE_BLOB != 0;
        self.context_init = negotiated & F_CONTEXT_INIT != 0;
        if let GpuTransportCfg::Pci { bars } = self.cfg {
            self.hostmem = bars.bases[4];
        }
        let event_idx = negotiated & RING_EVENT_IDX != 0;
        let (q, _) = {
            let t = match transport(&self.hal, &self.cfg) {
                Some(t) => t,
                None => return false,
            };
            match t.setup_queue(0, CTRL_Q_SIZE, event_idx, &self.hal) {
                Some(v) => v,
                None => return false,
            }
        };
        self.queue = Some(q);
        let (Some(cb), Some(rb)) = (
            unsafe { self.hal.dma_alloc(CMD_BUF_LEN, 64) },
            unsafe { self.hal.dma_alloc(RESP_BUF_LEN, 64) },
        ) else {
            return false;
        };
        self.cmd_buf = Some(cb);
        self.resp_buf = Some(rb);
        self.next_resource = 1;
        self.next_ctx = 1;
        if let Some(t) = transport(&self.hal, &self.cfg) {
            t.driver_ok();
        }
        true
    }

    /// Send one control command from the fixed `cmd_buf` (`cmd_len` bytes),
    /// wait for the response, copy it into `out` (up to `cap` bytes).
    /// Returns response length or negative errno.
    fn ctrl(&mut self, cmd_len: usize, out: *mut u8, cap: usize) -> i32 {
        let Some(cb) = self.cmd_buf else { return -19 };
        self.ctrl_dma(&cb, cmd_len, out, cap)
    }

    /// Like `ctrl` but copies the command bytes into the fixed `cmd_buf`
    /// first (used for commands built in a stack buffer).
    fn ctrl_copy(&mut self, data: &[u8], out: *mut u8, cap: usize) -> i32 {
        if data.len() > CMD_BUF_LEN { return -22; }
        let Some(cb) = self.cmd_buf else { return -19 };
        let slice = unsafe { core::slice::from_raw_parts_mut(cb.virt, CMD_BUF_LEN) };
        slice[..data.len()].copy_from_slice(data);
        self.ctrl(data.len(), out, cap)
    }

    /// Send one control command from an explicit DMA buffer (`cmd_dma`
    /// points at the command bytes), wait for the response.
    fn ctrl_dma(&mut self, cb: &DmaBuf, cmd_len: usize, out: *mut u8, cap: usize) -> i32 {
        let Some(rb) = self.resp_buf else { return -19 };
        let Some(q) = self.queue.as_mut() else { return -19 };
        let Some(h_cmd) = q.alloc_desc() else { return -16 };
        let Some(h_resp) = q.alloc_desc() else { q.free_chain(h_cmd); return -16 };
        unsafe { core::ptr::write_bytes(rb.virt, 0, RESP_BUF_LEN) };
        unsafe {
            self.hal.dma_sync_for_device(cb);
            self.hal.dma_sync_for_device(&rb);
        }
        q.set_desc(h_cmd, cb.dma, cmd_len as u32, DESC_F_NEXT, h_resp);
        q.set_desc(h_resp, rb.dma, RESP_BUF_LEN as u32, DESC_F_WRITE, u16::MAX);
        unsafe { q.publish(&self.hal, h_cmd) };
        if let Some(t) = transport(&self.hal, &self.cfg) {
            t.notify(0);
        }
        let mut spins = 0u32;
        loop {
            if let Some((id, len)) = self.queue.as_mut().and_then(|q| q.pop_used(&self.hal)) {
                if let Some(q) = self.queue.as_mut() {
                    q.free_chain(id as u16);
                }
                unsafe { self.hal.dma_sync_for_cpu(&rb) };
                let n = (len as usize).min(RESP_BUF_LEN);
                let data = unsafe { core::slice::from_raw_parts(rb.virt, n) };
                let ty = gpu::resp_type(data);
                if ty >= cmd::RESP_ERR_UNSPEC {
                    return -5;
                }
                if !out.is_null() && cap > 0 {
                    let c = n.min(cap);
                    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), out, c) };
                }
                return n as i32;
            }
            spins += 1;
            if spins > 400_000 {
                self.hal.log(0, "gpu: controlq timeout");
                return -5;
            }
            self.hal.delay_us(50);
        }
    }

    fn send_cmd(&mut self, c: &CmdBuf) -> i32 {
        let Some(cb) = self.cmd_buf else { return -19 };
        let slice = unsafe { core::slice::from_raw_parts_mut(cb.virt, CMD_BUF_LEN) };
        let s = c.as_slice();
        if s.len() > CMD_BUF_LEN { return -22; }
        slice[..s.len()].copy_from_slice(s);
        self.ctrl(s.len(), core::ptr::null_mut(), 0)
    }

    /// Send a raw command buffer (may exceed the fixed `CmdBuf`; allocated
    /// temporarily from the DMA arena).
    fn send_raw(&mut self, data: &[u8]) -> i32 {
        let Some(cb) = self.cmd_buf else { return -19 };
        if data.len() <= CMD_BUF_LEN {
            let slice = unsafe { core::slice::from_raw_parts_mut(cb.virt, CMD_BUF_LEN) };
            slice[..data.len()].copy_from_slice(data);
            return self.ctrl(data.len(), core::ptr::null_mut(), 0);
        }
        let Some(buf) = (unsafe { self.hal.dma_alloc(data.len(), 64) }) else { return -12 };
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), buf.virt, data.len()) };
        let r = self.ctrl_dma(&buf, data.len(), core::ptr::null_mut(), 0);
        unsafe { self.hal.dma_free(buf) };
        r
    }

    fn get_display_info(&mut self, modes: &mut [DisplayMode; MAX_SCANOUTS]) -> usize {
        let mut resp = [0u8; RESP_BUF_LEN];
        let c = CmdBuf::new(cmd::GET_DISPLAY_INFO);
        let Some(cb) = self.cmd_buf else { return 0 };
        let slice = unsafe { core::slice::from_raw_parts_mut(cb.virt, CMD_BUF_LEN) };
        let s = c.as_slice();
        slice[..s.len()].copy_from_slice(s);
        let n = self.ctrl(s.len(), resp.as_mut_ptr(), RESP_BUF_LEN);
        if n < 0 {
            return 0;
        }
        gpu::decode_display_info(&resp[..n as usize], modes)
    }

    fn setup_fb(&mut self, width: u32, height: u32, scanout: bool) -> i32 {
        let stride = width * 4;
        let size = (stride as usize) * (height as usize);
        let Some(fb) = (unsafe { self.hal.dma_alloc(size, 4096) }) else {
            return -12;
        };
        self.fb = Some(fb);
        self.width = width;
        self.height = height;
        self.stride = stride;
        let rid = self.next_resource;
        self.next_resource += 1;
        self.resource_id = rid;
        self.scanout_id = 0;

        // RESOURCE_CREATE_2D
        let mut c = CmdBuf::new(cmd::RESOURCE_CREATE_2D);
        c.u32(rid);
        c.u32(format::B8G8R8A8_UNORM);
        c.u32(width);
        c.u32(height);
        if self.send_cmd(&c) < 0 {
            return -5;
        }
        // RESOURCE_ATTACH_BACKING: cmd + mem_entry in one buffer.
        let mut ab = [0u8; 128];
        let mut c = CmdBuf::new(cmd::RESOURCE_ATTACH_BACKING);
        c.u32(rid);
        c.u32(1);
        let cmd_len = c.as_slice().len();
        ab[..cmd_len].copy_from_slice(c.as_slice());
        ab[cmd_len..cmd_len + 8].copy_from_slice(&fb.dma.to_le_bytes());
        ab[cmd_len + 8..cmd_len + 12].copy_from_slice(&(size as u32).to_le_bytes());
        ab[cmd_len + 12..cmd_len + 16].copy_from_slice(&0u32.to_le_bytes());
        if self.ctrl_copy(&ab[..cmd_len + MEM_ENTRY_LEN], core::ptr::null_mut(), 0) < 0 {
            return -5;
        }
        // SET_SCANOUT
        if scanout {
            let mut c = CmdBuf::new(cmd::SET_SCANOUT);
            c.rect(0, 0, width, height);
            c.u32(0);
            c.u32(rid);
            if self.send_cmd(&c) < 0 {
                return -5;
            }
        }
        self.ready = true;
        self.flush();
        0
    }

    fn flush(&mut self) -> i32 {
        self.flush_rect(0, 0, self.width, self.height)
    }

    fn flush_rect(&mut self, x: u32, y: u32, w: u32, h: u32) -> i32 {
        if !self.ready {
            return -19;
        }
        let (fw, fh) = (self.width, self.height);
        if x >= fw || y >= fh || w == 0 || h == 0 {
            return 0;
        }
        let w = w.min(fw - x);
        let h = h.min(fh - y);
        let rid = self.resource_id;
        let mut c = CmdBuf::new(cmd::TRANSFER_TO_HOST_2D);
        c.rect(x, y, w, h);
        c.u64((y as u64) * (self.stride as u64) + (x as u64) * 4);
        c.u32(rid);
        c.u32(0);
        if self.send_cmd(&c) < 0 {
            return -5;
        }
        let mut c = CmdBuf::new(cmd::RESOURCE_FLUSH);
        c.rect(x, y, w, h);
        c.u32(rid);
        c.u32(0);
        if self.send_cmd(&c) < 0 {
            return -5;
        }
        0
    }

    // ---- 3D (virgl) -----------------------------------------------------

    /// Create the 3D context. `capset` 0 = classic virgl (VIRGL/VIRGL2),
    /// `CAPSET_VENUS` = a Vulkan (Venus) context via `context_init`.
    fn ctx_create(&mut self, capset: u32) -> i32 {
        if !self.virgl {
            return -95;
        }
        let capset = if capset == 0 { CAPSET_VIRGL2 } else { capset };
        if self.ctx_id != 0 {
            return if self.ctx_capset == capset { 0 } else { -16 };
        }
        if capset != CAPSET_VIRGL && capset != CAPSET_VIRGL2 {
            if !self.context_init {
                return -95;
            }
        }
        let ctx = self.next_ctx;
        self.next_ctx += 1;
        // virtio_gpu_ctx_create: hdr(24) + nlen(4) + context_init(4) + name[64]
        let mut b = [0u8; HDR_LEN + 72];
        let mut c = CmdBuf::new(cmd3d::CTX_CREATE);
        c.u32(9);        // nlen: "easyosgl\0" (9 bytes incl. NUL)
        // context_init: 0 = classic virgl context; a capset id selects
        // `virgl_renderer_context_create_with_flags`.
        c.u32(if capset == CAPSET_VIRGL2 { 0 } else { capset });
        let name = if capset == CAPSET_VENUS { b"easyosvk\0" } else { b"easyosgl\0" };
        for i in 0..name.len() { b[HDR_LEN + 8 + i] = name[i]; }
        let hdr = c.as_slice();
        b[..hdr.len()].copy_from_slice(hdr);
        b[16..20].copy_from_slice(&ctx.to_le_bytes());
        let r = self.ctrl_copy(&b[..HDR_LEN + 8 + 64], core::ptr::null_mut(), 0);
        if r < 0 {
            return r;
        }
        self.ctx_id = ctx;
        self.ctx_capset = capset;
        0
    }

    /// Create a HOST3D blob resource (mappable; `blob_id == 0` makes
    /// virglrenderer allocate an anonymous shm).
    fn res_create_blob(&mut self, size: usize) -> Result<u32, i32> {
        if !self.virgl || !self.blob {
            return Err(-95);
        }
        if self.ctx_id == 0 {
            return Err(-22);
        }
        if size == 0 || size > HOSTMEM_LEN {
            return Err(-22);
        }
        let slot = match self.res.iter().position(|r| r.id == 0) {
            Some(i) => i,
            None => return Err(-28),
        };
        let rid = self.next_resource;
        self.next_resource += 1;
        // virtio_gpu_resource_create_blob:
        // hdr(24) + resource_id, blob_mem, blob_flags, nr_entries (16) +
        // blob_id(8) + size(8) = 56 bytes.
        let mut b = [0u8; HDR_LEN + 32];
        b[0..4].copy_from_slice(&cmd3d::RESOURCE_CREATE_BLOB.to_le_bytes());
        b[16..20].copy_from_slice(&self.ctx_id.to_le_bytes());
        let o = HDR_LEN;
        b[o..o + 4].copy_from_slice(&rid.to_le_bytes());
        b[o + 4..o + 8].copy_from_slice(&BLOB_MEM_HOST3D.to_le_bytes());
        b[o + 8..o + 12].copy_from_slice(&BLOB_FLAG_USE_MAPPABLE.to_le_bytes());
        b[o + 12..o + 16].copy_from_slice(&0u32.to_le_bytes()); // nr_entries
        b[o + 16..o + 24].copy_from_slice(&0u64.to_le_bytes()); // blob_id
        b[o + 24..o + 32].copy_from_slice(&(size as u64).to_le_bytes());
        let r = self.ctrl_copy(&b, core::ptr::null_mut(), 0);
        if r < 0 {
            return Err(-5);
        }
        self.res[slot] = Res3d {
            id: rid, width: 0, height: 0, format: 0, bind: 0, backing: None,
            size, is_blob: true, hm_off: 0, mapped: false,
        };
        Ok(rid)
    }

    /// Map a blob resource into the hostmem BAR window at `offset`.
    /// Returns the device's `map_info` cache hint.
    fn res_map_blob(&mut self, rid: u32, offset: u64) -> i32 {
        if self.hostmem == 0 {
            return -95;
        }
        let Some(i) = self.res.iter().position(|r| r.id == rid && r.is_blob) else {
            return -22;
        };
        let size = self.res[i].size as u64;
        if offset + size > HOSTMEM_LEN as u64 {
            return -22;
        }
        // virtio_gpu_resource_map_blob: hdr(24) + resource_id(4) + pad(4) + offset(8)
        let mut b = [0u8; HDR_LEN + 16];
        b[0..4].copy_from_slice(&cmd3d::RESOURCE_MAP_BLOB.to_le_bytes());
        b[HDR_LEN..HDR_LEN + 4].copy_from_slice(&rid.to_le_bytes());
        b[HDR_LEN + 8..HDR_LEN + 16].copy_from_slice(&offset.to_le_bytes());
        let mut resp = [0u8; 64];
        let r = self.ctrl_copy(&b, resp.as_mut_ptr(), 64);
        if r < (HDR_LEN + 8) as i32 {
            return -5;
        }
        let ty = u32::from_le_bytes(resp[0..4].try_into().unwrap());
        if ty != RESP_OK_MAP_INFO {
            return -5;
        }
        let map_info = u32::from_le_bytes(resp[HDR_LEN..HDR_LEN + 4].try_into().unwrap());
        self.res[i].hm_off = offset;
        self.res[i].mapped = true;
        map_info as i32
    }

    fn res_unmap_blob(&mut self, rid: u32) -> i32 {
        let Some(i) = self.res.iter().position(|r| r.id == rid && r.is_blob) else {
            return -22;
        };
        if !self.res[i].mapped {
            return 0;
        }
        // virtio_gpu_resource_unmap_blob: hdr(24) + resource_id(4) + pad(4)
        let mut b = [0u8; HDR_LEN + 8];
        b[0..4].copy_from_slice(&cmd3d::RESOURCE_UNMAP_BLOB.to_le_bytes());
        b[HDR_LEN..HDR_LEN + 4].copy_from_slice(&rid.to_le_bytes());
        let r = self.ctrl_copy(&b, core::ptr::null_mut(), 0);
        if r < 0 {
            return -5;
        }
        self.res[i].mapped = false;
        0
    }

    /// Copy `data` into a mapped blob's hostmem window at `off`.
    fn blob_write(&mut self, rid: u32, off: usize, data: &[u8]) -> i32 {
        let Some(r) = self.res.iter().find(|r| r.id == rid && r.is_blob) else {
            return -22;
        };
        if !r.mapped || off > r.size || data.len() > r.size - off {
            return -22;
        }
        if self.hostmem == 0 {
            return -95;
        }
        let dst = (self.hostmem as u64 + r.hm_off + off as u64) as *mut u8;
        unsafe {
            for i in 0..data.len() { core::ptr::write_volatile(dst.add(i), data[i]); }
        }
        0
    }

    /// Copy `out.len()` bytes of a mapped blob's hostmem window at `off`.
    fn blob_read(&mut self, rid: u32, off: usize, out: &mut [u8]) -> i32 {
        let Some(r) = self.res.iter().find(|r| r.id == rid && r.is_blob) else {
            return -22;
        };
        if !r.mapped || off > r.size || out.len() > r.size - off {
            return -22;
        }
        if self.hostmem == 0 {
            return -95;
        }
        let src = (self.hostmem as u64 + r.hm_off + off as u64) as *const u8;
        unsafe {
            for i in 0..out.len() { out[i] = core::ptr::read_volatile(src.add(i)); }
        }
        0
    }

    fn res_create_3d(&mut self, width: u32, height: u32, format: u32, bind: u32) -> Result<u32, i32> {
        if !self.virgl {
            return Err(-95);
        }
        let size = (width as usize) * (height as usize) * 4;
        if size == 0 {
            return Err(-22);
        }
        let slot = match self.res.iter().position(|r| r.id == 0) {
            Some(i) => i,
            None => return Err(-28),
        };
        let Some(backing) = (unsafe { self.hal.dma_alloc(size, 4096) }) else {
            return Err(-12);
        };
        let rid = self.next_resource;
        self.next_resource += 1;
        // virtio_gpu_resource_create_3d: hdr + 12 u32
        let mut c = CmdBuf::new(cmd3d::RESOURCE_CREATE_3D);
        c.u32(rid);
        c.u32(2); // target = PIPE_TEXTURE_2D
        c.u32(format);
        c.u32(bind);
        c.u32(width);
        c.u32(height);
        c.u32(1); // depth
        c.u32(1); // array_size
        c.u32(0); // last_level
        c.u32(0); // nr_samples
        c.u32(1); // flags = VIRTIO_GPU_RESOURCE_FLAG_Y_0_TOP
        c.u32(0); // padding
        if self.send_cmd(&c) < 0 {
            unsafe { self.hal.dma_free(backing) };
            return Err(-5);
        }
        // Attach the DMA backing.
        let mut ab = [0u8; 128];
        let mut c = CmdBuf::new(cmd::RESOURCE_ATTACH_BACKING);
        c.u32(rid);
        c.u32(1);
        let cmd_len = c.as_slice().len();
        ab[..cmd_len].copy_from_slice(c.as_slice());
        ab[cmd_len..cmd_len + 8].copy_from_slice(&backing.dma.to_le_bytes());
        ab[cmd_len + 8..cmd_len + 12].copy_from_slice(&(size as u32).to_le_bytes());
        ab[cmd_len + 12..cmd_len + 16].copy_from_slice(&0u32.to_le_bytes());
        if self.ctrl_copy(&ab[..cmd_len + MEM_ENTRY_LEN], core::ptr::null_mut(), 0) < 0 {
            let mut u = CmdBuf::new(cmd::RESOURCE_UNREF);
            u.u32(rid);
            let _ = self.send_cmd(&u);
            unsafe { self.hal.dma_free(backing) };
            return Err(-5);
        }
        self.res[slot] = Res3d { id: rid, width, height, format, bind, backing: Some(backing), size, is_blob: false, hm_off: 0, mapped: false };
        Ok(rid)
    }

    fn res_attach_ctx(&mut self, rid: u32) -> i32 {
        if self.ctx_id == 0 {
            return -22;
        }
        let mut b = [0u8; HDR_LEN + 8];
        // hdr: type, flags, fence_id(2), ctx_id, ring_idx+pad
        b[0..4].copy_from_slice(&cmd3d::CTX_ATTACH_RESOURCE.to_le_bytes());
        b[16..20].copy_from_slice(&self.ctx_id.to_le_bytes());
        b[HDR_LEN..HDR_LEN + 4].copy_from_slice(&rid.to_le_bytes());
        self.ctrl_copy(&b, core::ptr::null_mut(), 0)
    }

    fn res_submit_3d(&mut self, rid: u32, cmd: &[u8]) -> i32 {
        if self.ctx_id == 0 {
            return -22;
        }
        if cmd.len() < 4 || cmd.len() % 4 != 0 {
            return -22;
        }
        // hdr(24) + size(4) + padding(4) + cmd stream
        let total = HDR_LEN + 8 + cmd.len();
        let Some(buf) = (unsafe { self.hal.dma_alloc(total, 64) }) else { return -12 };
        unsafe {
            core::ptr::write_bytes(buf.virt, 0, total);
            core::ptr::copy_nonoverlapping(cmd.as_ptr(), buf.virt.add(HDR_LEN + 8), cmd.len());
        }
        let mut hdr = [0u8; HDR_LEN + 8];
        hdr[0..4].copy_from_slice(&cmd3d::SUBMIT_3D.to_le_bytes());
        hdr[16..20].copy_from_slice(&self.ctx_id.to_le_bytes());
        hdr[HDR_LEN..HDR_LEN + 4].copy_from_slice(&(cmd.len() as u32).to_le_bytes());
        unsafe { core::ptr::copy_nonoverlapping(hdr.as_ptr(), buf.virt, HDR_LEN + 8) };
        let r = self.ctrl_dma(&buf, total, core::ptr::null_mut(), 0);
        unsafe { self.hal.dma_free(buf) };
        let _ = rid;
        if r < 0 { -5 } else { 0 }
    }

    fn res_transfer(&mut self, rid: u32, to_host: bool, offset: u64) -> i32 {
        let res = match self.res.iter().find(|r| r.id == rid) {
            Some(r) => *r,
            None => return -22,
        };
        let stride = res.width * 4;
        let size = (stride as u64) * (res.height as u64);
        let mut b = [0u8; HDR_LEN + 56];
        let ty = if to_host { cmd3d::TRANSFER_TO_HOST_3D } else { cmd3d::TRANSFER_FROM_HOST_3D };
        b[0..4].copy_from_slice(&ty.to_le_bytes());
        b[16..20].copy_from_slice(&self.ctx_id.to_le_bytes());
        // box: x,y,z,w,h,d (6 u32 at offset HDR_LEN)
        let box_off = HDR_LEN;
        b[box_off + 12..box_off + 16].copy_from_slice(&res.width.to_le_bytes());
        b[box_off + 16..box_off + 20].copy_from_slice(&res.height.to_le_bytes());
        b[box_off + 20..box_off + 24].copy_from_slice(&1u32.to_le_bytes());
        // offset (u64) at +24, resource_id at +32, level at +36, stride at +40, layer_stride at +44
        b[box_off + 24..box_off + 32].copy_from_slice(&offset.to_le_bytes());
        b[box_off + 32..box_off + 36].copy_from_slice(&rid.to_le_bytes());
        b[box_off + 40..box_off + 44].copy_from_slice(&stride.to_le_bytes());
        // layer_stride = stride * height (virglrenderer check_iov_bounds
        // requires it >= the full 2D layer size).
        b[box_off + 44..box_off + 48].copy_from_slice(&(stride.saturating_mul(res.height)).to_le_bytes());
        let _ = size;
        let r = self.ctrl_copy(&b[..HDR_LEN + 48], core::ptr::null_mut(), 0);
        if r < 0 { -5 } else { 0 }
    }

    fn res_backing_ptr(&mut self, rid: u32) -> *mut u8 {
        match self.res.iter().find(|r| r.id == rid) {
            Some(r) => match r.backing { Some(b) => b.virt, None => core::ptr::null_mut() },
            None => core::ptr::null_mut(),
        }
    }

    fn res_unref(&mut self, rid: u32) -> i32 {
        if let Some(i) = self.res.iter().position(|r| r.id == rid) {
            if self.res[i].is_blob && self.res[i].mapped {
                let _ = self.res_unmap_blob(rid);
            }
            let r = self.res[i];
            let mut u = CmdBuf::new(cmd::RESOURCE_UNREF);
            u.u32(rid);
            let _ = self.send_cmd(&u);
            if let Some(b) = r.backing { unsafe { self.hal.dma_free(b) }; }
            self.res[i].id = 0;
            self.res[i].backing = None;
            self.res[i].is_blob = false;
            self.res[i].mapped = false;
            0
        } else {
            -22
        }
    }

    /// Query capset `index` (GET_CAPSET_INFO) and return
    /// `(capset_id, max_version, max_size)`, or zeros when unsupported.
    fn capset_info(&mut self, index: u32) -> (u32, u32, u32) {
        let mut b = [0u8; HDR_LEN + 8];
        b[0..4].copy_from_slice(&cmd3d::GET_CAPSET_INFO.to_le_bytes());
        b[HDR_LEN..HDR_LEN + 4].copy_from_slice(&index.to_le_bytes());
        let mut resp = [0u8; 64];
        let Some(cb) = self.cmd_buf else { return (0, 0, 0) };
        let slice = unsafe { core::slice::from_raw_parts_mut(cb.virt, CMD_BUF_LEN) };
        slice[..b.len()].copy_from_slice(&b);
        let n = self.ctrl(b.len(), resp.as_mut_ptr(), 64);
        if n < (HDR_LEN + 16) as i32 { return (0, 0, 0); }
        let ty = u32::from_le_bytes(resp[0..4].try_into().unwrap());
        if ty != 0x1102 { return (0, 0, 0); } // RESP_OK_CAPSET_INFO
        let id = u32::from_le_bytes(resp[HDR_LEN..HDR_LEN + 4].try_into().unwrap());
        let ver = u32::from_le_bytes(resp[HDR_LEN + 4..HDR_LEN + 8].try_into().unwrap());
        let size = u32::from_le_bytes(resp[HDR_LEN + 8..HDR_LEN + 12].try_into().unwrap());
        (id, ver, size)
    }

    /// Find the advertised capset `target` (0..8 index scan).
    fn find_capset(&mut self, target: u32) -> (u32, u32, u32) {
        for idx in 0..8u32 {
            let (id, ver, size) = self.capset_info(idx);
            if id == 0 { break; }
            if id == target { return (id, ver, size); }
        }
        (0, 0, 0)
    }
}

fn with_dev<R>(f: impl FnOnce(&mut GpuState) -> R) -> Option<R> {
    unsafe {
        let ptr = core::ptr::addr_of_mut!(GPU);
        (*ptr).as_mut().map(f)
    }
}

unsafe fn init_with(hal: *const HalTable, cfg: GpuTransportCfg) -> i32 {
    if hal.is_null() || IN_USE.swap(true, Ordering::SeqCst) {
        return -1;
    }
    let mut st = GpuState {
        hal: HalPtr(hal),
        cfg,
        queue: None,
        negotiated: 0,
        cmd_buf: None,
        resp_buf: None,
        fb: None,
        width: 0,
        height: 0,
        stride: 0,
        resource_id: 0,
        scanout_id: 0,
        next_resource: 1,
        ready: false,
        virgl: false,
        ctx_id: 0,
        next_ctx: 1,
        res: [Res3d { id: 0, width: 0, height: 0, format: 0, bind: 0, backing: None, size: 0, is_blob: false, hm_off: 0, mapped: false }; MAX_RES3D],
        blob: false,
        context_init: false,
        ctx_capset: 0,
        hostmem: 0,
    };
    if !st.init() {
        IN_USE.store(false, Ordering::SeqCst);
        return -2;
    }
    GPU = Some(st);
    0
}

// ---- public C-ABI-compatible entry points used by virtio-gpud ------------

pub unsafe fn init_pci(hal: *const HalTable, bars: &BarMap) -> i32 {
    init_with(hal, GpuTransportCfg::Pci { bars: *bars })
}
pub unsafe fn init_mmio(hal: *const HalTable, base: usize) -> i32 {
    init_with(hal, GpuTransportCfg::Mmio { base })
}

pub fn features() -> u64 { with_dev(|d| d.negotiated).unwrap_or(0) }
pub fn has_virgl() -> bool { with_dev(|d| d.virgl).unwrap_or(false) }
pub fn has_blob() -> bool { with_dev(|d| d.blob).unwrap_or(false) }
pub fn has_context_init() -> bool { with_dev(|d| d.context_init).unwrap_or(false) }
pub fn has_hostmem() -> bool { with_dev(|d| d.hostmem != 0).unwrap_or(false) }
pub fn width() -> u32 { with_dev(|d| d.width).unwrap_or(0) }
pub fn height() -> u32 { with_dev(|d| d.height).unwrap_or(0) }
pub fn stride() -> u32 { with_dev(|d| d.stride).unwrap_or(0) }
pub fn framebuffer() -> *mut u8 { with_dev(|d| d.fb.map(|b| b.virt).unwrap_or(core::ptr::null_mut())).unwrap_or(core::ptr::null_mut()) }
pub fn flush() -> i32 { with_dev(|d| d.flush()).unwrap_or(-19) }
pub fn flush_rect(x: u32, y: u32, w: u32, h: u32) -> i32 { with_dev(|d| d.flush_rect(x, y, w, h)).unwrap_or(-19) }

pub fn display_info(x: &mut u32, y: &mut u32, w: &mut u32, h: &mut u32) -> i32 {
    with_dev(|d| {
        let mut modes = [DisplayMode::default(); MAX_SCANOUTS];
        let n = d.get_display_info(&mut modes);
        for m in modes.iter().take(n) {
            if m.enabled != 0 && m.width > 0 && m.height > 0 {
                *x = m.x; *y = m.y; *w = m.width; *h = m.height;
                return 0;
            }
        }
        -2
    }).unwrap_or(-19)
}

pub fn framebuffer_init(w: u32, h: u32) -> i32 {
    with_dev(|d| d.setup_fb(w, h, true)).unwrap_or(-19)
}

pub fn capset_info(index: u32) -> (u32, u32, u32) { with_dev(|d| d.capset_info(index)).unwrap_or((0, 0, 0)) }
pub fn find_capset(target: u32) -> (u32, u32, u32) { with_dev(|d| d.find_capset(target)).unwrap_or((0, 0, 0)) }

/// Create the 3D context (idempotent): `capset` 0 = classic virgl,
/// `CAPSET_VENUS` = Venus (Vulkan). Returns 0 on success.
pub fn ctx_create(capset: u32) -> i32 { with_dev(|d| d.ctx_create(capset)).unwrap_or(-19) }
/// Create a HOST3D blob resource (size <= HOSTMEM_LEN); returns the rid.
pub fn res_create_blob(size: usize) -> Result<u32, i32> {
    with_dev(|d| d.res_create_blob(size)).unwrap_or(Err(-19))
}
/// Map a blob into the hostmem BAR at `offset`; returns map_info or -errno.
pub fn res_map_blob(rid: u32, offset: u64) -> i32 { with_dev(|d| d.res_map_blob(rid, offset)).unwrap_or(-19) }
pub fn res_unmap_blob(rid: u32) -> i32 { with_dev(|d| d.res_unmap_blob(rid)).unwrap_or(-19) }
/// Write `data` into a mapped blob's hostmem window.
pub fn blob_write(rid: u32, off: usize, data: &[u8]) -> i32 { with_dev(|d| d.blob_write(rid, off, data)).unwrap_or(-19) }
/// Read `out.len()` bytes from a mapped blob's hostmem window.
pub fn blob_read(rid: u32, off: usize, out: &mut [u8]) -> i32 { with_dev(|d| d.blob_read(rid, off, out)).unwrap_or(-19) }
/// Create a 3D resource backed by our DMA arena; returns the resource id.
pub fn res_create_3d(w: u32, h: u32, format: u32, bind: u32) -> Result<u32, i32> {
    with_dev(|d| d.res_create_3d(w, h, format, bind)).unwrap_or(Err(-19))
}
pub fn res_attach_ctx(rid: u32) -> i32 { with_dev(|d| d.res_attach_ctx(rid)).unwrap_or(-19) }
/// Submit a virgl command stream to the context (rid is the resource the
/// stream renders to, used only for bookkeeping/validation).
pub fn res_submit_3d(rid: u32, cmd: &[u8]) -> i32 { with_dev(|d| d.res_submit_3d(rid, cmd)).unwrap_or(-19) }
pub fn res_transfer_to_host(rid: u32, offset: u64) -> i32 { with_dev(|d| d.res_transfer(rid, true, offset)).unwrap_or(-19) }
pub fn res_transfer_from_host(rid: u32, offset: u64) -> i32 { with_dev(|d| d.res_transfer(rid, false, offset)).unwrap_or(-19) }
pub fn res_backing(rid: u32) -> *mut u8 { with_dev(|d| d.res_backing_ptr(rid)).unwrap_or(core::ptr::null_mut()) }
pub fn res_size(rid: u32) -> usize {
    with_dev(|d| d.res.iter().find(|r| r.id == rid).map(|r| r.size).unwrap_or(0)).unwrap_or(0)
}
pub fn res_unref(rid: u32) -> i32 { with_dev(|d| d.res_unref(rid)).unwrap_or(-19) }
