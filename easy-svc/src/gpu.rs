//! Typed client for coreland `virtio-gpud` (`IF_DISPLAY`, interface kind 8).
//!
//! `virtio-gpud` serves the virtio-gpu device: the 2D scanout framebuffer
//! (`OP_INFO`/`OP_FB`/`OP_FLUSH`/`OP_PRESENT_FRAME`) and, when the device
//! offers `VIRTIO_GPU_F_VIRGL` (QEMU `virtio-gpu-gl-pci` with a GL display),
//! the 3D virgl path:
//!
//! * `caps()` — negotiated features, `has_virgl()` / `has_blob()` /
//!   `has_context_init()` / `has_hostmem()`;
//! * `ctx_create(capset)` — create the 3D context (`CAPSET_VIRGL` = classic
//!   virgl/OpenGL, `CAPSET_VENUS` = Vulkan via `context_init`);
//! * `res_create_3d(w, h, format, bind)` -> resource id;
//! * `res_attach(rid)` — attach the resource to the context;
//! * `res_submit(rid, cmd)` — submit a virgl command stream (4-byte aligned);
//! * `res_transfer_to_host(rid, offset)` / `res_transfer_from_host(rid, offset)`;
//! * `res_read(rid, offset, frame)` / `res_write(rid, offset, frame)` — bulk
//!   read/write of the resource backing through a caller-owned Frame;
//! * `res_unref(rid)`;
//! * `capset_info(index)` -> `(id, max_version, max_size)` and
//!   `capset_find(id)` -> `(id, max_version, max_size)` (zeros when absent);
//! * Venus blob resources: `blob_create(size)` -> rid, `blob_map(rid, offset)`
//!   (maps into the hostmem BAR window, returns map_info), `blob_unmap(rid)`,
//!   `blob_write(rid, offset, frame, len)` / `blob_read(rid, offset, frame, len)`;
//! * zero-copy: `blob_bar_page(index)` returns the hostmem BAR page count and
//!   transfers the 4 KiB Frame cap of BAR page `index` so the client can map
//!   the BAR window into its own VSpace and access blob data in place.
//!
//! The client is `#![deny(unsafe_code)]`-compatible.

use crate::errno;
use crate::session::Reply;
use easyrt::safe::{Endpoint, Frame};

/// virtio-gpud opcodes (mirror `virtio-gpud/src/main.rs`).
pub const OP_INFO: u32 = 0x20;
pub const OP_FB: u32 = 0x21;
pub const OP_FLUSH: u32 = 0x22;
pub const OP_PRESENT_FRAME: u32 = 0x23;
pub const OP_CAPS: u32 = 0x24;
pub const OP_3D_CTX_CREATE: u32 = 0x25;
pub const OP_3D_RES_CREATE: u32 = 0x26;
pub const OP_3D_RES_ATTACH: u32 = 0x27;
pub const OP_3D_SUBMIT: u32 = 0x28;
pub const OP_3D_TRANSFER_TO_HOST: u32 = 0x29;
pub const OP_3D_TRANSFER_FROM_HOST: u32 = 0x2A;
pub const OP_3D_RES_READ: u32 = 0x2B;
pub const OP_3D_RES_WRITE: u32 = 0x2C;
pub const OP_3D_RES_UNREF: u32 = 0x2D;
pub const OP_3D_CAPSET_INFO: u32 = 0x2E;
pub const OP_3D_CAPSET_FIND: u32 = 0x2F;
pub const OP_3D_BLOB_CREATE: u32 = 0x30;
pub const OP_3D_BLOB_MAP: u32 = 0x31;
pub const OP_3D_BLOB_UNMAP: u32 = 0x32;
pub const OP_3D_BLOB_WRITE: u32 = 0x33;
pub const OP_3D_BLOB_READ: u32 = 0x34;
pub const OP_3D_BLOB_BAR: u32 = 0x35;

/// `caps()` flag bit: the device negotiated VIRTIO_GPU_F_VIRGL (bit 62:
/// the session reply envelope reserves bit 63 for the error flag).
pub const CAP_VIRGL: u64 = 1 << 62;
/// `caps()` flag bit: VIRTIO_GPU_F_RESOURCE_BLOB negotiated (bit 61).
pub const CAP_BLOB: u64 = 1 << 61;
/// `caps()` flag bit: VIRTIO_GPU_F_CONTEXT_INIT negotiated (bit 60).
pub const CAP_CONTEXT_INIT: u64 = 1 << 60;
/// `caps()` flag bit: a hostmem BAR window is mapped (bit 59).
pub const CAP_HOSTMEM: u64 = 1 << 59;

/// Capset ids (virtio_gpu.h).
pub const CAPSET_VIRGL: u32 = 1;
pub const CAPSET_VIRGL2: u32 = 2;
/// Venus (Vulkan) capset id.
pub const CAPSET_VENUS: u32 = 4;

/// Host-memory BAR window size granted by init (8 x 4 KiB pages).
pub const HOSTMEM_LEN: u64 = 32768;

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

/// Typed client over a virtio-gpud request endpoint capability.
pub struct GpuClient {
    ep: Endpoint,
}

fn decode(m: easyrt::safe::Message) -> Result<u64, u32> {
    let r = Reply(m.word(0));
    if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
}

impl GpuClient {
    /// Wrap the endpoint granted for `IF_DISPLAY` (virtio-gpud).
    pub fn new(ep: Endpoint) -> GpuClient { GpuClient { ep } }

    /// Borrow a virtio-gpud endpoint cap at `slot` (not deleted on drop).
    pub fn from_slot(slot: u64) -> Result<GpuClient, u32> {
        Endpoint::borrow_slot(slot).map(GpuClient::new).map_err(|_| errno::EINVAL)
    }

    fn call(&self, op: u32, words: &[u64]) -> Result<u64, u32> {
        decode(self.ep.call(op as u64, words))
    }

    /// Scanout geometry `(width, height)` (`OP_INFO`).
    pub fn info(&self) -> Result<(u32, u32), u32> {
        self.call(OP_INFO, &[]).map(|v| ((v & 0xffff) as u32, ((v >> 16) & 0xffff) as u32))
    }

    /// Negotiated feature bits (`OP_CAPS`); `CAP_VIRGL` is set when the
    /// device offers VIRTIO_GPU_F_VIRGL.
    pub fn caps(&self) -> Result<u64, u32> {
        self.call(OP_CAPS, &[])
    }

    /// True when the virtio-gpu device negotiated the VIRGL (3D) feature.
    pub fn has_virgl(&self) -> bool {
        self.caps().map(|c| c & CAP_VIRGL != 0).unwrap_or(false)
    }
    /// True when the device negotiated blob resources (Venus).
    pub fn has_blob(&self) -> bool {
        self.caps().map(|c| c & CAP_BLOB != 0).unwrap_or(false)
    }
    /// True when the device negotiated context_init (Venus contexts).
    pub fn has_context_init(&self) -> bool {
        self.caps().map(|c| c & CAP_CONTEXT_INIT != 0).unwrap_or(false)
    }
    /// True when the driver mapped the hostmem BAR (Venus reply stream).
    pub fn has_hostmem(&self) -> bool {
        self.caps().map(|c| c & CAP_HOSTMEM != 0).unwrap_or(false)
    }

    /// Create the 3D context (`OP_3D_CTX_CREATE`, idempotent). `capset` 0 or
    /// `CAPSET_VIRGL`/`CAPSET_VIRGL2` = classic virgl (OpenGL), `CAPSET_VENUS`
    /// = Venus (Vulkan, requires `CAP_CONTEXT_INIT`).
    pub fn ctx_create(&self, capset: u32) -> Result<(), u32> {
        self.call(OP_3D_CTX_CREATE, &[capset as u64]).map(|_| ())
    }

    /// Create a 3D resource (width, height, virgl format, bind flags);
    /// returns the resource id.
    pub fn res_create_3d(&self, w: u32, h: u32, format: u32, bind: u32) -> Result<u32, u32> {
        let wh = (w as u64 & 0xffff) | ((h as u64 & 0xffff) << 16);
        self.call(OP_3D_RES_CREATE, &[wh, format as u64, bind as u64]).map(|v| v as u32)
    }

    /// Attach the resource to the context.
    pub fn res_attach(&self, rid: u32) -> Result<(), u32> {
        self.call(OP_3D_RES_ATTACH, &[rid as u64]).map(|_| ())
    }

    /// Submit a virgl command stream from `frame` (`len` bytes) to the context.
    pub fn res_submit(&self, rid: u32, frame: &Frame, len: u64) -> Result<(), u32> {
        let m = self.ep.call_with_caps(OP_3D_SUBMIT as u64, &[rid as u64, len], &[frame.slot()]);
        decode(m).map(|_| ())
    }

    /// `TRANSFER_TO_HOST_3D` at `offset` (guest backing -> host resource).
    pub fn res_transfer_to_host(&self, rid: u32, offset: u64) -> Result<(), u32> {
        self.call(OP_3D_TRANSFER_TO_HOST, &[rid as u64, offset]).map(|_| ())
    }

    /// `TRANSFER_FROM_HOST_3D` at `offset` (host resource -> guest backing).
    pub fn res_transfer_from_host(&self, rid: u32, offset: u64) -> Result<(), u32> {
        self.call(OP_3D_TRANSFER_FROM_HOST, &[rid as u64, offset]).map(|_| ())
    }

    /// Copy `len` bytes of the resource backing at `offset` into `frame`.
    pub fn res_read(&self, rid: u32, offset: u64, frame: &Frame, len: u64) -> Result<(), u32> {
        let m = self.ep.call_with_caps(OP_3D_RES_READ as u64, &[rid as u64, offset, len], &[frame.slot()]);
        decode(m).map(|_| ())
    }

    /// Copy `len` bytes of `frame` into the resource backing at `offset`.
    pub fn res_write(&self, rid: u32, offset: u64, frame: &Frame, len: u64) -> Result<(), u32> {
        let m = self.ep.call_with_caps(OP_3D_RES_WRITE as u64, &[rid as u64, offset, len], &[frame.slot()]);
        decode(m).map(|_| ())
    }

    /// Destroy a 3D resource.
    pub fn res_unref(&self, rid: u32) -> Result<(), u32> {
        self.call(OP_3D_RES_UNREF, &[rid as u64]).map(|_| ())
    }

    /// Capset `index` advertised by the device: `(id, max_version, max_size)`.
    pub fn capset_info(&self, index: u32) -> Result<(u32, u32, u32), u32> {
        self.call(OP_3D_CAPSET_INFO, &[index as u64]).map(|v| {
            ((v & 0xffff) as u32, ((v >> 16) & 0xffff) as u32, ((v >> 32) & 0xffff_ffff) as u32)
        })
    }

    /// Look up capset `id`: `(id, max_version, max_size)`; `id == 0` when the
    /// device does not advertise it.
    pub fn capset_find(&self, id: u32) -> Result<(u32, u32, u32), u32> {
        self.call(OP_3D_CAPSET_FIND, &[id as u64]).map(|v| {
            ((v & 0xffff) as u32, ((v >> 16) & 0xffff) as u32, ((v >> 32) & 0xffff_ffff) as u32)
        })
    }

    /// Create a HOST3D mappable blob resource (`OP_3D_BLOB_CREATE`) for a
    /// Venus context; returns the resource id. `size` <= [`HOSTMEM_LEN`].
    pub fn blob_create(&self, size: u32) -> Result<u32, u32> {
        self.call(OP_3D_BLOB_CREATE, &[size as u64]).map(|v| v as u32)
    }

    /// Map a blob into the hostmem BAR window at `offset` (`OP_3D_BLOB_MAP`);
    /// returns the device's `map_info` cache hint.
    pub fn blob_map(&self, rid: u32, offset: u64) -> Result<u32, u32> {
        self.call(OP_3D_BLOB_MAP, &[rid as u64, offset]).map(|v| v as u32)
    }

    /// Unmap a blob from the hostmem BAR (`OP_3D_BLOB_UNMAP`).
    pub fn blob_unmap(&self, rid: u32) -> Result<(), u32> {
        self.call(OP_3D_BLOB_UNMAP, &[rid as u64]).map(|_| ())
    }

    /// Write `len` bytes of `frame` into a mapped blob at `offset`.
    pub fn blob_write(&self, rid: u32, offset: u64, frame: &Frame, len: u64) -> Result<(), u32> {
        let m = self.ep.call_with_caps(OP_3D_BLOB_WRITE as u64,
            &[rid as u64, offset, len], &[frame.slot()]);
        decode(m).map(|_| ())
    }

    /// Read `len` bytes of a mapped blob at `offset` into `frame`.
    pub fn blob_read(&self, rid: u32, offset: u64, frame: &Frame, len: u64) -> Result<(), u32> {
        let m = self.ep.call_with_caps(OP_3D_BLOB_READ as u64,
            &[rid as u64, offset, len], &[frame.slot()]);
        decode(m).map(|_| ())
    }

    /// Zero-copy hostmem BAR access: request BAR page `index` (0..count-1).
    /// Returns the BAR page count and the owned 4 KiB Frame of that page
    /// (map it with `Frame::map_self`; blob windows at `offset` in the BAR
    /// appear at `va + offset`). The caller unmaps/drops the Frame when done.
    pub fn blob_bar_page(&self, index: u64) -> Result<(u64, Frame), u32> {
        let m = self.ep.call_with_caps(OP_3D_BLOB_BAR as u64, &[index], &[]);
        let r = Reply(m.word(0));
        if r.is_err() { return Err(r.errno()); }
        match m.cap {
            Some(easyrt::safe::ReceivedCap::Frame(f)) => Ok((r.value(), f)),
            _ => Err(errno::EINVAL),
        }
    }
}
