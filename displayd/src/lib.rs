//! displayd — the shared display buffer manager (mechanism only).
//!
//! Core servers keep **mechanism**: `virtio-gpu` owns the device/scanout,
//! `displayd` owns the buffer lifecycle shared by every display client
//! (unixulator's `/dev/fb0`, andrulator, darwulator, cube's compositor):
//!
//!   * a framebuffer arena made of one or more 2 MiB Frames granted at
//!     startup (seL4 has only 4 KiB / 2 MiB / 1 GiB Frames), split into
//!     `MAX_BUFFERS` scanout buffers of `w*h*4` bytes (XRGB8888);
//!   * acquire / release / present (which buffer is on screen) with strict
//!     ownership (a buffer is either free, owned by a client, or presented);
//!   * damage rectangle accumulation for a presented buffer;
//!   * geometry + arena description so a client can map the same Frame and
//!     write pixels directly (zero copy);
//!   * an optional flush hook (the `virtio-gpu` flush) invoked on present.
//!
//! **No policy**: compositing, window layout, focus, which zone owns which
//! region, and Wayland/X11 protocol stay in userland compositors. displayd
//! only hands out buffers and records who presented what.

#![no_std]
#![allow(unsafe_code)]

pub mod service;

#[cfg(test)]
extern crate std;

use easy_svc::errno;

pub const OP_INFO: u32 = 1;
pub const OP_ACQUIRE: u32 = 2;
pub const OP_RELEASE: u32 = 3;
pub const OP_PRESENT: u32 = 4;
pub const OP_PRESENTED: u32 = 5;
pub const OP_DAMAGE: u32 = 6;
pub const OP_DAMAGE_TAKE: u32 = 7;
pub const OP_STRIDE: u32 = 8;
pub const OP_ARENA: u32 = 9;
/// Hand the caller the framebuffer arena Frame capability (the client maps the
/// same physical pages via Page_Map and writes pixels zero-copy at the buffer
/// offsets reported by `buffer_offset`).
pub const OP_GET_FRAME: u32 = 10;
/// Number of 2 MiB arena Frames backing `OP_ARENA` bytes.
pub const OP_FRAME_COUNT: u32 = 11;

/// seL4 has no 4/8 MiB Frame type; an arena larger than 2 MiB is built from
/// N x 2 MiB Frames (`OP_GET_FRAME` arg = frame index).
pub const ARENA_FRAME_BITS: u32 = 21;
pub const ARENA_FRAME_BYTES: u64 = 1u64 << ARENA_FRAME_BITS;
/// Maximum number of arena Frames a single displayd instance can hold.
pub const MAX_ARENA_FRAMES: usize = 32;

pub const MAX_BUFFERS: usize = 3;
/// Maximum number of scanout heads (multi-head desktops / per-zone heads).
pub const MAX_HEADS: usize = 4;
/// Number of heads supported by this displayd instance (default 1 = classic
/// single-head behaviour; `OP_HEAD_COUNT` reports it).
pub const OP_HEAD_COUNT: u32 = 12;
/// Per-head operations: word0 carries the head id (0..heads), arg carries the
/// buffer id; replies use the global buffer id `head * MAX_BUFFERS + local`.
pub const OP_ACQUIRE_HEAD: u32 = 13;
pub const OP_RELEASE_HEAD: u32 = 14;
pub const OP_PRESENT_HEAD: u32 = 15;
pub const OP_PRESENTED_HEAD: u32 = 16;
pub const OP_DAMAGE_HEAD: u32 = 17;
pub const OP_GET_FRAME_HEAD: u32 = 18;
pub const MAX_DAMAGE: usize = 16;

/// One damage rectangle (pixel coordinates).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BufState {
    Free,
    Owned,
    Presented,
}

#[derive(Clone, Copy)]
struct Buf {
    state: BufState,
    owner: u64,
    dirty: bool,
    damage_n: usize,
    damage: [Rect; MAX_DAMAGE],
}

/// Geometry + buffer pool + damage tracking. `flush` is called whenever a
/// buffer is presented (the server wires it to virtio-gpu's flush; tests can
/// count calls).
pub struct Display {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    /// Total scanout buffers across all heads (`heads * MAX_BUFFERS`), each
    /// head owning `MAX_BUFFERS` consecutive buffer ids.
    bufs: [Buf; MAX_HEADS * MAX_BUFFERS],
    /// Currently presented global buffer id per head.
    presented: [Option<u8>; MAX_HEADS],
    /// Number of active heads (1..=MAX_HEADS).
    heads: usize,
    flush_count: u64,
    /// Flush callback invoked on present; returns false on device error.
    pub flush_hook: Option<fn() -> bool>,
}

const EMPTY_BUF: Buf = Buf {
    state: BufState::Free, owner: 0, dirty: false, damage_n: 0,
    damage: [Rect { x: 0, y: 0, w: 0, h: 0 }; MAX_DAMAGE],
};

impl Display {
    pub fn new(width: u32, height: u32, bpp: u32) -> Display {
        Display {
            width, height, bpp,
            bufs: [EMPTY_BUF; MAX_HEADS * MAX_BUFFERS],
            presented: [None; MAX_HEADS],
            heads: 1,
            flush_count: 0,
            flush_hook: None,
        }
    }

    /// Multi-head display: `heads` independent scanout heads over one geometry,
    /// each with its own `MAX_BUFFERS` buffer pool (`1..=MAX_HEADS`).
    pub fn with_heads(width: u32, height: u32, bpp: u32, heads: usize) -> Display {
        let mut d = Display::new(width, height, bpp);
        d.heads = heads.clamp(1, MAX_HEADS);
        d
    }

    /// Number of scanout heads.
    pub fn heads(&self) -> usize { self.heads }
    /// Total number of buffers across all heads.
    pub fn buffer_count(&self) -> usize { self.heads * MAX_BUFFERS }

    /// Bytes per scanline.
    pub fn stride(&self) -> u32 { self.width * (self.bpp / 8) }
    /// Bytes per buffer (`stride * height`).
    pub fn buffer_bytes(&self) -> u32 { self.stride() * self.height }
    /// Total arena size for all buffers of all heads.
    pub fn arena_bytes(&self) -> u32 { self.buffer_bytes() * (self.heads * MAX_BUFFERS) as u32 }
    /// Number of 2 MiB Frames needed to back the whole arena (at least 1).
    pub fn arena_frames(&self) -> u32 {
        let bytes = self.arena_bytes() as u64;
        let n = (bytes + ARENA_FRAME_BYTES - 1) / ARENA_FRAME_BYTES;
        if n == 0 { 1 } else { n as u32 }
    }
    /// Byte offset of global buffer `id` inside the arena.
    pub fn buffer_offset(&self, id: u8) -> Option<u32> {
        if (id as usize) < self.heads * MAX_BUFFERS { Some(id as u32 * self.buffer_bytes()) } else { None }
    }
    pub fn flush_count(&self) -> u64 { self.flush_count }

    /// P6.27 least privilege for `OP_GET_FRAME`: the arena is shared at 2
    /// MiB-Frame granularity, so a client only receives a Frame that covers
    /// its own buffer(s) or currently-unowned (free) buffers. A Frame
    /// overlapping a buffer owned by another client is denied.
    pub fn frame_access(&self, frame_idx: usize, owner: u64) -> bool {
        if frame_idx >= self.arena_frames() as usize { return false; }
        let f_lo = frame_idx as u64 * ARENA_FRAME_BYTES;
        let f_hi = f_lo + ARENA_FRAME_BYTES;
        let bsz = self.buffer_bytes() as u64;
        if bsz == 0 { return false; }
        let n = self.heads * MAX_BUFFERS;
        for i in 0..n {
            let lo = i as u64 * bsz;
            let hi = lo + bsz;
            if hi <= f_lo || lo >= f_hi { continue; }
            let b = &self.bufs[i];
            if b.state != BufState::Free && b.owner != owner && owner != 0 {
                return false;
            }
        }
        true
    }

    /// Acquire a free buffer for `owner` (a client/session badge). Returns
    /// the buffer id, or ENOSPC when all buffers are in use.
    pub fn acquire(&mut self, owner: u64) -> Result<u8, u32> { self.acquire_head(0, owner) }

    /// Acquire a free buffer on `head`; returns its global buffer id.
    pub fn acquire_head(&mut self, head: usize, owner: u64) -> Result<u8, u32> {
        if head >= self.heads { return Err(errno::EINVAL); }
        if self.width == 0 || self.height == 0 || self.bpp != 32 { return Err(errno::EINVAL); }
        for k in 0..MAX_BUFFERS {
            let i = head * MAX_BUFFERS + k;
            if self.bufs[i].state == BufState::Free {
                self.bufs[i].state = BufState::Owned;
                self.bufs[i].owner = owner;
                self.bufs[i].dirty = false;
                self.bufs[i].damage_n = 0;
                return Ok(i as u8);
            }
        }
        Err(errno::ENOSPC)
    }

    /// Release a buffer. A presented buffer cannot be released until another
    /// buffer is presented (or the presented one is released by its owner,
    /// which clears the screen state).
    pub fn release(&mut self, id: u8, owner: u64) -> Result<(), u32> {
        let i = self.idx(id)?;
        match self.bufs[i].state {
            BufState::Free => Err(errno::EINVAL),
            _ if self.bufs[i].owner != owner && owner != 0 => Err(errno::EACCES),
            _ => {
                for h in 0..self.heads {
                    if self.presented[h] == Some(id) { self.presented[h] = None; }
                }
                self.bufs[i] = EMPTY_BUF;
                Ok(())
            }
        }
    }

    /// Present buffer `id` (on-screen). Flushes the device if a hook is set.
    pub fn present(&mut self, id: u8, owner: u64) -> Result<(), u32> {
        let i = self.idx(id)?;
        if self.bufs[i].state == BufState::Free { return Err(errno::EINVAL); }
        if self.bufs[i].owner != owner && owner != 0 { return Err(errno::EACCES); }
        let head = (id as usize) / MAX_BUFFERS;
        if head >= self.heads { return Err(errno::EINVAL); }
        if self.presented[head] != Some(id) {
            if let Some(p) = self.presented[head] {
                if self.bufs[p as usize].state == BufState::Presented {
                    self.bufs[p as usize].state = BufState::Owned;
                }
            }
            self.presented[head] = Some(id);
            self.bufs[i].state = BufState::Presented;
        }
        self.flush_count += 1;
        if let Some(h) = self.flush_hook {
            if !h() { return Err(errno::EIO); }
        }
        Ok(())
    }

    /// Currently presented buffer id on head 0, or None.
    pub fn presented(&self) -> Option<u8> { self.presented[0] }

    /// Currently presented buffer id on `head`.
    pub fn presented_head(&self, head: usize) -> Option<u8> {
        if head >= self.heads { None } else { self.presented[head] }
    }

    /// Add a damage rectangle to buffer `id` (clamped to the screen, dropped
    /// if empty; coalesced with an identical existing rect).
    pub fn damage(&mut self, id: u8, owner: u64, r: Rect) -> Result<(), u32> {
        let i = self.idx(id)?;
        if self.bufs[i].state == BufState::Free { return Err(errno::EINVAL); }
        if self.bufs[i].owner != owner && owner != 0 { return Err(errno::EACCES); }
        if r.x as u32 >= self.width || r.y as u32 >= self.height { return Err(errno::EINVAL); }
        let x = r.x as u32;
        let y = r.y as u32;
        let w = core::cmp::min(r.w as u32, self.width - x);
        let h = core::cmp::min(r.h as u32, self.height - y);
        if w == 0 || h == 0 { return Err(errno::EINVAL); }
        let cr = Rect { x: x as u16, y: y as u16, w: w as u16, h: h as u16 };
        let b = &mut self.bufs[i];
        b.dirty = true;
        if b.damage[..b.damage_n].iter().any(|&d| d == cr) { return Ok(()); }
        if b.damage_n >= MAX_DAMAGE {
            // Overflow: merge into one bounding rectangle.
            let mut x0 = cr.x as u32; let mut y0 = cr.y as u32;
            let mut x1 = cr.x as u32 + cr.w as u32; let mut y1 = cr.y as u32 + cr.h as u32;
            for d in b.damage[..b.damage_n].iter() {
                x0 = x0.min(d.x as u32); y0 = y0.min(d.y as u32);
                x1 = x1.max(d.x as u32 + d.w as u32); y1 = y1.max(d.y as u32 + d.h as u32);
            }
            b.damage_n = 1;
            b.damage[0] = Rect { x: x0 as u16, y: y0 as u16, w: (x1 - x0) as u16, h: (y1 - y0) as u16 };
        } else {
            b.damage[b.damage_n] = cr;
            b.damage_n += 1;
        }
        Ok(())
    }

    /// Drain damage rectangles of buffer `id` into `out` as 8-byte records
    /// `[x u16][y u16][w u16][h u16]`; returns records written (0 when clean).
    pub fn take_damage(&mut self, id: u8, owner: u64, out: &mut [u8]) -> Result<usize, u32> {
        let i = self.idx(id)?;
        if self.bufs[i].state == BufState::Free { return Err(errno::EINVAL); }
        if self.bufs[i].owner != owner && owner != 0 { return Err(errno::EACCES); }
        let b = &mut self.bufs[i];
        let max = out.len() / 8;
        let n = core::cmp::min(b.damage_n, max);
        for k in 0..n {
            let r = b.damage[k];
            let o = k * 8;
            out[o..o + 2].copy_from_slice(&r.x.to_le_bytes());
            out[o + 2..o + 4].copy_from_slice(&r.y.to_le_bytes());
            out[o + 4..o + 6].copy_from_slice(&r.w.to_le_bytes());
            out[o + 6..o + 8].copy_from_slice(&r.h.to_le_bytes());
        }
        // shift remaining rects (when the caller buffer was smaller than the list)
        if n < b.damage_n {
            for k in n..b.damage_n { b.damage[k - n] = b.damage[k]; }
            b.damage_n -= n;
        } else {
            b.damage_n = 0;
        }
        if b.damage_n == 0 { b.dirty = false; }
        Ok(n)
    }

    /// Encode OP_INFO reply: width | height<<16 | bpp<<32.
    pub fn info_word(&self) -> u64 {
        self.width as u64 | ((self.height as u64) << 16) | ((self.bpp as u64) << 32)
    }

    fn idx(&self, id: u8) -> Result<usize, u32> {
        if (id as usize) < self.heads * MAX_BUFFERS { Ok(id as usize) } else { Err(errno::EINVAL) }
    }
}

/// Dispatch one protocol request against `d` (pure logic, host-testable and
/// used by the ring-3 server loop). `owner` is the caller's session badge.
/// `data_va`/`data_len` is the caller data buffer used by OP_DAMAGE_TAKE.
pub fn dispatch(d: &mut Display, op: u32, arg: u32, word0: u64, owner: u64,
                data_va: *mut u8, data_len: usize) -> Result<u64, u32> {
    match op {
        OP_INFO => Ok(d.info_word()),
        OP_ACQUIRE => d.acquire(owner).map(|id| id as u64),
        OP_RELEASE => d.release(arg as u8, owner).map(|_| 0),
        OP_PRESENT => d.present(arg as u8, owner).map(|_| 0),
        OP_PRESENTED => d.presented().map(|id| id as u64).ok_or(errno::ENOENT),
        OP_STRIDE => Ok(d.stride() as u64),
        OP_ARENA => Ok(d.arena_bytes() as u64),
        OP_FRAME_COUNT => Ok(d.arena_frames() as u64),
        OP_GET_FRAME => Ok(1),
        OP_HEAD_COUNT => Ok(d.heads() as u64),
        OP_ACQUIRE_HEAD => d.acquire_head(word0 as usize, owner).map(|id| id as u64),
        OP_RELEASE_HEAD => d.release(arg as u8, owner).map(|_| 0),
        OP_PRESENT_HEAD => d.present(arg as u8, owner).map(|_| 0),
        OP_PRESENTED_HEAD => d.presented_head(word0 as usize).map(|id| id as u64).ok_or(errno::ENOENT),
        OP_DAMAGE_HEAD => {
            let r = Rect {
                x: ((word0 >> 32) & 0xffff) as u16,
                y: ((word0 >> 48) & 0xffff) as u16,
                w: ((word0 >> 16) & 0xffff) as u16,
                h: (word0 & 0xffff) as u16,
            };
            d.damage(arg as u8, owner, r).map(|_| 0)
        }
        OP_GET_FRAME_HEAD => Ok(1),
        OP_DAMAGE => {
            // arg = buffer id; word0 = rect packed x|y<<16|w<<32|h<<48 (u16 each)
            let r = Rect {
                x: (word0 & 0xffff) as u16,
                y: ((word0 >> 16) & 0xffff) as u16,
                w: ((word0 >> 32) & 0xffff) as u16,
                h: ((word0 >> 48) & 0xffff) as u16,
            };
            d.damage(arg as u8, owner, r).map(|_| 0)
        }
        OP_DAMAGE_TAKE => {
            if data_va.is_null() || data_len == 0 { return Err(errno::EINVAL); }
            let out = unsafe { core::slice::from_raw_parts_mut(data_va, data_len) };
            d.take_damage(arg as u8, owner, out).map(|n| n as u64)
        }
        _ => Err(errno::ENOSYS),
    }
}

const _: u32 = OP_STRIDE;
const _: u32 = OP_ARENA;

#[cfg(test)]
mod tests_host;
