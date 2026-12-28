//! Typed client for coreland `displayd` (`IF_DISPLAY_MGR`, interface kind 14).
//!
//! `displayd` owns the framebuffer arena: each buffer is `w*h*bpp/8` bytes
//! inside one or more 2 MiB arena Frames (seL4's largest RAM Frame), split
//! with [`buffer_offset`]. A client acquires a buffer, maps the arena Frame
//! returned by [`DisplayClient::get_frame`], paints it, and presents it:
//!
//! ```ignore
//! use easyrt::safe::Endpoint;
//! use easy_svc::display::DisplayClient;
//!
//! let ep = Endpoint::borrow_slot(startup::cap_slot(2).unwrap()).unwrap();
//! let mut d = DisplayClient::new(ep);
//! let info = d.info().unwrap();
//! let id = d.acquire().unwrap();
//! let frame = d.get_frame(0).unwrap();
//! // map `frame` with easyrt::safe::Frame::map_self, paint pixels at
//! // `info.buffer_offset(id)` ...
//! d.present(id).unwrap();
//! ```
//!
//! The client is `#![deny(unsafe_code)]`-compatible: capability transfer uses
//! `easyrt::safe::Endpoint::call_with_caps` / `Message::cap`, and the returned
//! arena Frame is an owned `easyrt::safe::Frame`.

use crate::errno;
use crate::ipc::RECV_SLOT;
use crate::session::Reply;
use easyrt::safe::{Endpoint, Frame, ReceivedCap};

/// displayd protocol constants (kept in sync with `displayd/src/lib.rs`;
/// easy-svc cannot depend on the server crate without a cycle).
pub const OP_INFO: u32 = 1;
pub const OP_ACQUIRE: u32 = 2;
pub const OP_RELEASE: u32 = 3;
pub const OP_PRESENT: u32 = 4;
pub const OP_PRESENTED: u32 = 5;
pub const OP_DAMAGE: u32 = 6;
pub const OP_DAMAGE_TAKE: u32 = 7;
pub const OP_STRIDE: u32 = 8;
pub const OP_ARENA: u32 = 9;
pub const OP_GET_FRAME: u32 = 10;
pub const OP_FRAME_COUNT: u32 = 11;
/// Maximum number of scanout buffers in the displayd arena.
pub const MAX_BUFFERS: usize = 3;
/// Maximum damage rectangles per buffer.
pub const MAX_DAMAGE: usize = 16;
/// seL4's largest RAM Frame (2 MiB); the arena is built from these.
pub const ARENA_FRAME_BYTES: u64 = 2 << 20;

/// Decoded `OP_INFO` geometry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DisplayInfo {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
}

impl DisplayInfo {
    /// Decode `width | height<<16 | bpp<<32`.
    pub const fn from_word(w: u64) -> DisplayInfo {
        DisplayInfo { width: (w & 0xffff) as u32, height: ((w >> 16) & 0xffff) as u32, bpp: ((w >> 32) & 0xff) as u32 }
    }
    /// Encode `width | height<<16 | bpp<<32`.
    pub const fn word(&self) -> u64 {
        self.width as u64 | ((self.height as u64) << 16) | ((self.bpp as u64) << 32)
    }
    /// Bytes per scanline.
    pub const fn stride(&self) -> u32 { self.width * (self.bpp / 8) }
    /// Bytes per buffer (`stride * height`).
    pub const fn buffer_bytes(&self) -> u32 { self.stride() * self.height }
    /// Byte offset of buffer `id` inside the arena (see [`buffer_offset`]).
    pub const fn buffer_offset(&self, id: u8) -> u64 { id as u64 * self.buffer_bytes() as u64 }
    /// Total arena bytes for all three buffers.
    pub const fn arena_bytes(&self) -> u64 { self.buffer_bytes() as u64 * MAX_BUFFERS as u64 }
    /// Number of 2 MiB Frames backing the arena.
    pub const fn arena_frames(&self) -> u64 {
        let n = (self.arena_bytes() + ARENA_FRAME_BYTES - 1) / ARENA_FRAME_BYTES;
        if n == 0 { 1 } else { n }
    }
}

/// One damage rectangle (pixel coordinates).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DamageRect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

/// Typed client over a displayd request endpoint capability.
pub struct DisplayClient {
    ep: Endpoint,
}

fn decode(m: easyrt::safe::Message) -> Result<u64, u32> {
    let r = Reply(m.word(0));
    if r.is_err() { Err(r.errno()) } else { Ok(r.value()) }
}

impl DisplayClient {
    /// Wrap the endpoint granted for `IF_DISPLAY_MGR`.
    pub fn new(ep: Endpoint) -> DisplayClient { DisplayClient { ep } }

    /// Borrow a displayd endpoint cap at `slot` (not deleted on drop).
    pub fn from_slot(slot: u64) -> Result<DisplayClient, u32> {
        Endpoint::borrow_slot(slot).map(DisplayClient::new).map_err(|_| errno::EINVAL)
    }

    fn call(&self, op: u32, words: &[u64]) -> Result<u64, u32> {
        decode(self.ep.call(op as u64, words))
    }

    /// Geometry (`OP_INFO`).
    pub fn info(&self) -> Result<DisplayInfo, u32> {
        self.call(OP_INFO, &[]).map(DisplayInfo::from_word)
    }

    /// Acquire a free buffer owned by this session; returns its buffer id.
    pub fn acquire(&self) -> Result<u8, u32> {
        self.call(OP_ACQUIRE, &[0]).map(|v| v as u8)
    }

    /// Release buffer `id`.
    pub fn release(&self, id: u8) -> Result<(), u32> {
        self.call(OP_RELEASE, &[id as u64]).map(|_| ())
    }

    /// Present buffer `id` on screen.
    pub fn present(&self, id: u8) -> Result<(), u32> {
        self.call(OP_PRESENT, &[id as u64]).map(|_| ())
    }

    /// Currently presented buffer id, or `ENOENT` when none.
    pub fn presented(&self) -> Result<u8, u32> {
        self.call(OP_PRESENTED, &[]).map(|v| v as u8)
    }

    /// Add a damage rectangle to buffer `id`.
    pub fn damage(&self, id: u8, r: DamageRect) -> Result<(), u32> {
        let w = r.x as u64 | ((r.y as u64) << 16) | ((r.w as u64) << 32) | ((r.h as u64) << 48);
        self.call(OP_DAMAGE, &[id as u64, w]).map(|_| ())
    }

    /// Drain up to `rects.len()` damage rectangles of buffer `id` through a
    /// caller-owned Frame (mapped at `va` with at least `rects.len()*8`
    /// bytes). Returns the number of rectangles written.
    pub fn damage_take(&self, id: u8, frame: &Frame) -> Result<u64, u32> {
        // word0 = op arg (buffer id), word1 = word0 of dispatch, word2 = len.
        let len = 8u64 * MAX_DAMAGE as u64;
        let m = self.ep.call_with_caps(OP_DAMAGE_TAKE as u64, &[id as u64, 0, len], &[frame.slot()]);
        decode(m)
    }

    /// Bytes per scanline (`OP_STRIDE`).
    pub fn stride(&self) -> Result<u64, u32> {
        self.call(OP_STRIDE, &[])
    }

    /// Arena bytes (`OP_ARENA`).
    pub fn arena(&self) -> Result<u64, u32> {
        self.call(OP_ARENA, &[])
    }

    /// Number of 2 MiB arena Frames (`OP_FRAME_COUNT`).
    pub fn frame_count(&self) -> Result<u64, u32> {
        self.call(OP_FRAME_COUNT, &[])
    }

    /// Get the owned arena Frame `index` (`OP_GET_FRAME`); the returned
    /// capability is deleted on drop (`easyrt::safe::Frame`).
    pub fn get_frame(&self, index: u64) -> Result<Frame, u32> {
        let m = self.ep.call_with_caps(OP_GET_FRAME as u64, &[index], &[]);
        let r = Reply(m.word(0));
        if r.is_err() { return Err(r.errno()); }
        match m.cap {
            Some(ReceivedCap::Frame(f)) => Ok(f),
            _ => Err(errno::EINVAL),
        }
    }

    // ---- multi-head desktops (issue #1) --------------------------------

    /// Number of scanout heads advertised by the server (`OP_HEAD_COUNT`).
    pub fn head_count(&self) -> Result<u64, u32> {
        self.call(OP_HEAD_COUNT, &[])
    }

    /// Acquire a buffer on `head`; returns its global buffer id
    /// (`head * MAX_BUFFERS + local`).
    pub fn acquire_head(&self, head: u64) -> Result<u8, u32> {
        self.call(OP_ACQUIRE_HEAD, &[0, head]).map(|v| v as u8)
    }

    /// Release a buffer (global buffer id) on `head`.
    pub fn release_head(&self, head: u64, id: u8) -> Result<(), u32> {
        self.call(OP_RELEASE_HEAD, &[id as u64, head]).map(|_| ())
    }

    /// Present a buffer (global id) on `head`.
    pub fn present_head(&self, head: u64, id: u8) -> Result<(), u32> {
        self.call(OP_PRESENT_HEAD, &[id as u64, head]).map(|_| ())
    }

    /// Buffer currently presented on `head` (`ENOENT` when none).
    pub fn presented_head(&self, head: u64) -> Result<u8, u32> {
        self.call(OP_PRESENTED_HEAD, &[head]).map(|v| v as u8)
    }
}

/// Receive-slot used by the legacy raw client helpers below.
pub const CLIENT_RECV_SLOT: u64 = RECV_SLOT;

// Multi-head protocol opcodes (kept in sync with displayd/src/lib.rs).
pub const OP_HEAD_COUNT: u32 = 12;
pub const OP_ACQUIRE_HEAD: u32 = 13;
pub const OP_RELEASE_HEAD: u32 = 14;
pub const OP_PRESENT_HEAD: u32 = 15;
pub const OP_PRESENTED_HEAD: u32 = 16;
pub const OP_DAMAGE_HEAD: u32 = 17;
pub const OP_GET_FRAME_HEAD: u32 = 18;
/// Maximum number of scanout heads (multi-head desktops).
pub const MAX_HEADS: usize = 4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_roundtrip_and_geometry() {
        let info = DisplayInfo { width: 128, height: 96, bpp: 32 };
        let w = info.word();
        assert_eq!(w & 0xffff, 128);
        assert_eq!((w >> 16) & 0xffff, 96);
        assert_eq!((w >> 32) & 0xff, 32);
        assert_eq!(DisplayInfo::from_word(w), info);
        assert_eq!(info.stride(), 128 * 4);
        assert_eq!(info.buffer_bytes(), 128 * 4 * 96);
        assert_eq!(info.buffer_offset(2), 2 * info.buffer_bytes() as u64);
        assert_eq!(info.arena_frames(), 1);
        let big = DisplayInfo { width: 1024, height: 768, bpp: 32 };
        assert_eq!(big.arena_bytes(), 9 * 1024 * 1024);
        assert_eq!(big.arena_frames(), 5);
        assert_eq!(big.buffer_offset(1), 3 * 1024 * 1024);
    }
}
