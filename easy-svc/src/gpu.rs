//! Typed client for coreland `virtio-gpud` (`IF_DISPLAY`, interface kind 8).
//!
//! `virtio-gpud` serves the virtio-gpu device: the 2D scanout framebuffer
//! (`OP_INFO`/`OP_FB`/`OP_FLUSH`/`OP_PRESENT_FRAME`) and, when the device
//! offers `VIRTIO_GPU_F_VIRGL` (QEMU `virtio-gpu-gl-pci` with a GL display),
//! the 3D virgl path:
//!
//! * `caps()` — negotiated features, `has_virgl()`;
//! * `ctx_create()` — create the virgl context;
//! * `res_create_3d(w, h, format, bind)` -> resource id;
//! * `res_attach(rid)` — attach the resource to the context;
//! * `res_submit(rid, cmd)` — submit a virgl command stream (4-byte aligned);
//! * `res_transfer_to_host(rid, offset)` / `res_transfer_from_host(rid, offset)`;
//! * `res_read(rid, offset, frame)` / `res_write(rid, offset, frame)` — bulk
//!   read/write of the resource backing through a caller-owned Frame;
//! * `res_unref(rid)`;
//! * `capset_info()` -> `(id, max_version, max_size)`.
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

/// `caps()` flag bit: the device negotiated VIRTIO_GPU_F_VIRGL (bit 62:
/// the session reply envelope reserves bit 63 for the error flag).
pub const CAP_VIRGL: u64 = 1 << 62;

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

    /// Create the virgl context (`OP_3D_CTX_CREATE`, idempotent).
    pub fn ctx_create(&self) -> Result<(), u32> {
        self.call(OP_3D_CTX_CREATE, &[]).map(|_| ())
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

    /// First capset advertised by the device: `(id, max_version, max_size)`.
    pub fn capset_info(&self) -> Result<(u32, u32, u32), u32> {
        self.call(OP_3D_CAPSET_INFO, &[]).map(|v| {
            ((v & 0xffff) as u32, ((v >> 16) & 0xffff) as u32, ((v >> 32) & 0xffff_ffff) as u32)
        })
    }
}
