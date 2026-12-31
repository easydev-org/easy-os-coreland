//! displayd — ring-3 display buffer manager server (mechanism only).
//!
//! Clients (unixulator `/dev/fb0`, andrulator, darwulator, compositors) talk
//! to displayd over the session protocol; displayd owns the framebuffer arena
//! (a Frame it maps write/read at `ARENA_VA`) and the buffer/damage state.
//! On present it calls the `virtio-gpu` flush endpoint (cap[4], optional).
//!
//! Startup caps: cap[0] = request endpoint, cap[1] = Reply object,
//!   cap[2 .. 2+N] = framebuffer arena Frames (N = arena_frames() for the
//!            manifest geometry; each is a 2 MiB Frame mapped RW contiguously
//!            at ARENA_VA + i*2MiB; clients get frame i via OP_GET_FRAME
//!            arg = i), cap[2+N] = optional virtio-gpu request endpoint
//!            (present -> OP_FLUSH 0x22).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{session, startup, Request, Server};

#[cfg(target_arch = "riscv64")]
const ARENA_VA: u64 = 0x3D_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const ARENA_VA: u64 = 0x7000_3000_0000;
/// virtio-gpu server flush opcode (see virtio-gpu).
const GPU_OP_FLUSH: u32 = 0x22;
/// virtio-gpu scanout present from a caller Frame (issue #14): extra cap 0 =
/// source Frame, word0 = byte offset in the Frame. Copies into the scanout
/// resource and flushes.
const GPU_OP_PRESENT_FRAME: u32 = 0x23;

/// Flush proxy: lets Display's flush hook reach the virtio-gpu endpoint.
static mut GPU_EP: u64 = 0;
#[allow(dead_code)]
static mut GPU_REP: u64 = 0;
fn gpu_flush() -> bool {
    unsafe {
        if GPU_EP == 0 { return true; }
        // virtio-gpu OP_FLUSH = 0x22, reply = one word envelope (0 = ok).
        let info = e::mi_new(GPU_OP_FLUSH as u64, 0, 0, 1);
        let words = [0u64];
        e::call(GPU_EP, info, &words, &[]);
        let mut r = [0u64; 4];
        let (ri, _) = e::ipc_get_msg(&mut r);
        let _ = ri;
        (r[0] & (1 << 63)) == 0
    }
}

/// Copy one region of an arena Frame into the GPU scanout framebuffer
/// (issue #14). `dst_off` is the byte offset in the scanout fb (w*h*4),
/// `src_off` the byte offset inside the 2 MiB Frame, `len` the byte count.
/// The caller runs OP_FLUSH after all segments are copied.
fn gpu_present_chunk(frame_cap: u64, dst_off: u64, src_off: u64, len: u64) -> bool {
    unsafe {
        if GPU_EP == 0 || len == 0 { return true; }
        e::ipc_set_receive_slot(e::SELF_CNODE, easy_svc::ipc::RECV_SLOT, e::ROOT_DEPTH as u64);
        let info = e::mi_new(GPU_OP_PRESENT_FRAME as u64, 0, 1, 3);
        let words = [dst_off, src_off, len, 0u64];
        let caps = [frame_cap];
        e::call(GPU_EP, info, &words, &caps);
        let mut r = [0u64; 4];
        let (ri, _) = e::ipc_get_msg(&mut r);
        let _ = ri;
        (r[0] & (1 << 63)) == 0
    }
}

struct DisplaySrv {
    d: displayd::Display,
    /// Scratch frame for OP_DAMAGE_TAKE_HEAD (the caller data buffer).
    data: [u8; 128],
    /// Startup framebuffer arena Frame caps (granted by init/manifest). The
    /// frame selected by OP_GET_FRAME's arg is transferred by capability
    /// (seL4 reply extra cap) to callers, which Page_Map it into their VSpace.
    arena_caps: [u64; displayd::MAX_ARENA_FRAMES],
    arena_n: usize,
}

impl Server for DisplaySrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let owner = req.badge;
        let len = req.word(2) as usize;
        let cap = req.cap(0);
        let r = if cap != 0 && len > 0 && len <= self.data.len() && req.op == displayd::OP_DAMAGE_TAKE_HEAD {
            // The data buffer arrived as a Frame capability: map it in our
            // VSpace and hand our VA to the dispatcher.
            unsafe {
                match easy_svc::ipc::with_recv_frame(&req, true, |va| {
                    displayd::dispatch(&mut self.d, req.op, req.arg, req.word(0), owner, va, len)
                }) {
                    Some(x) => x,
                    None => Err(easy_svc::errno::EINVAL),
                }
            }
        } else {
            displayd::dispatch(&mut self.d, req.op, req.arg, req.word(0), owner,
                               self.data.as_mut_ptr(), self.data.len())
        };
        if req.op == displayd::OP_PRESENT_HEAD && !r.is_err() {
            // Forward the presented buffer's arena bytes to the scanout. A
            // buffer can be larger than one 2 MiB Frame (1024x768x32 = 3 MiB),
            // so copy it segment by segment from each backing Frame, then
            // flush once.
            let id = req.arg as usize;
            if id < self.d.buffer_count() {
                let mut off = (id as u64) * (self.d.buffer_bytes() as u64);
                let mut left = self.d.buffer_bytes() as u64;
                let mut dst = 0u64;
                while left > 0 {
                    let fidx = (off / displayd::ARENA_FRAME_BYTES) as usize;
                    let src_off = off % displayd::ARENA_FRAME_BYTES;
                    let chunk = core::cmp::min(left, displayd::ARENA_FRAME_BYTES - src_off);
                    if fidx >= self.arena_n || self.arena_caps[fidx] == 0
                        || !gpu_present_chunk(self.arena_caps[fidx], dst, src_off, chunk)
                    {
                        return session::Action::Reply(session::reply_result(Err(easy_svc::errno::EIO)));
                    }
                    off += chunk;
                    dst += chunk;
                    left -= chunk;
                }
                if !gpu_flush() {
                    return session::Action::Reply(session::reply_result(Err(easy_svc::errno::EIO)));
                }
            }
        }
        if req.op == displayd::OP_GET_FRAME && !r.is_err() {
            let idx = req.arg as usize;
            if idx >= self.arena_n {
                return session::Action::Reply(session::reply_result(Err(easy_svc::errno::EINVAL)));
            }
            // P6.27: only a client owning a buffer in this 2 MiB Frame (or a
            // Frame with no owner) may receive its capability.
            if !self.d.frame_access(idx, owner) {
                return session::Action::Reply(session::reply_result(Err(easy_svc::errno::EACCES)));
            }
            let mut caps = [0u64; e::MSG_MAX_EXTRA_CAPS];
            caps[0] = self.arena_caps[idx];
            return session::Action::ReplyCaps(session::reply_result(r), caps, 1);
        }
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        // Geometry from the startup env `DISPLAY_GEO=<w>:<h>:<bpp>` (manifest
        // env); default 64x48x32 when absent. Needed before reading caps: the
        // number of 2 MiB arena Frames depends on the geometry.
        let mut w = 64u32;
        let mut h = 48u32;
        let mut bpp = 32u32;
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
                if any || vals[0] != 0 { w = vals[0]; h = vals[1]; bpp = vals[2]; }
                break;
            }
        }
        // Optional multi-head desktops: DISPLAY_HEADS=<n> (1..=MAX_HEADS).
        let mut heads = 1usize;
        for i in 0..8 {
            let mut buf = [0u8; 64];
            let n = easy_svc::startup::env(i, &mut buf);
            if n == 0 { break; }
            if let Some(rest) = buf[..n].strip_prefix(b"DISPLAY_HEADS=") {
                let mut v = 0usize;
                for &c in rest { if c.is_ascii_digit() { v = v * 10 + (c - b'0') as usize; } }
                if v >= 1 { heads = v; }
                break;
            }
        }
        let d = displayd::Display::with_heads(if w == 0 { 64 } else { w }, if h == 0 { 48 } else { h }, if bpp == 0 { 32 } else { bpp }, heads);
        let nframes = (d.arena_frames() as usize).min(displayd::MAX_ARENA_FRAMES);
        // Startup cap convention declared in service.rs / service.ncl:
        //   cap[0] = OwnEndpoint, cap[1] = OwnReply,
        //   cap[2..2+N] = N x AllocFrame(21) arena Frames,
        //   cap[2+N] = Interface(IF_DISPLAY) = virtio-gpu endpoint.
        let ep = startup::cap_slot(0).unwrap_or(0);
        let rep = startup::cap_slot(1).unwrap_or(0);
        if ep == 0 || rep == 0 {
            e::console_write(b"[displayd] missing caps\n");
            e::exit(1);
        }
        let mut arena_caps = [0u64; displayd::MAX_ARENA_FRAMES];
        for i in 0..nframes {
            let c = startup::cap_slot(2 + i).unwrap_or(0);
            if c == 0 {
                e::console_write(b"[displayd] missing arena frame\n");
                e::exit(1);
            }
            arena_caps[i] = c;
            let va = ARENA_VA + (i as u64) * displayd::ARENA_FRAME_BYTES;
            if easy_svc::caps::frame_map(c, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
                e::console_write(b"[displayd] arena map failed\n");
                e::exit(1);
            }
        }
        let gpu_ep = startup::cap_slot(2 + nframes).unwrap_or(0);
        GPU_EP = gpu_ep;
        // Present forwards the arena buffer via OP_PRESENT_FRAME + OP_FLUSH
        // (see handle); keep the Display flush_hook unset to avoid a redundant
        // flush.
        session::serve(ep, rep, DisplaySrv { d, data: [0; 128], arena_caps, arena_n: nframes })
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[displayd] panic\n");
    e::exit(127)
}
