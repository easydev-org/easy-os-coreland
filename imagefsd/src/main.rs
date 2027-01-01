//! fs-image — ring-3 read-only filesystem server for CUBEIMG1 images.
//!
//! Implements the shared FsSession protocol (`easy_svc::fs`) over an image
//! mapped into this server's VSpace. The backend (`ImageFs`) is in `lib.rs`,
//! the wire handling in `easy_svc::fsd::FsSession`.
//!
//! Startup caps: cap[0] = request endpoint, cap[1] = Reply object,
//! cap[2] = image Frame (mapped RW here, the image itself is read-only).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{fsd, session, startup, Request, Server};

/// Content-store blob reader: pulls rootfs bytes on demand from the `store`
/// server over IF_STORE using `OP_GET_FRAME` (issue #8). One request transfers
/// a 2 MiB Frame window (the granted image window, unused for disk rootfs) and
/// the store fills it with the requested range via bulk disk reads; the old
/// inline `OP_GET` path was capped at 896 bytes per RPC and forced a separate
/// store IPC plus head/tail block requests for every chunk.
const BLOB_WIN_BYTES: usize = 2 << 20;
#[cfg(target_arch = "riscv64")]
const BLOB_WIN_VA: u64 = 0x3D_C000_0000;
#[cfg(not(target_arch = "riscv64"))]
const BLOB_WIN_VA: u64 = 0x7000_8000_0000;

struct StoreBlob { ep: u64, frame: u64, win: *mut u8 }
impl imagefsd::BlobReader for StoreBlob {
    fn read_blob(&mut self, off: u64, out: &mut [u8]) -> usize {
        let mut done = 0usize;
        while done < out.len() {
            let want = (out.len() - done).min(BLOB_WIN_BYTES);
            let words = [unsafe { ROOTFS_HASH }, off + done as u64, want as u64, 0u64];
            let info = e::mi_new(0x81 /*OP_GET_FRAME*/, 0, 1, 4);
            let caps = [self.frame];
            let o = unsafe { e::call(self.ep, info, &words, &caps) };
            if e::mi_label(o) != 0 { break; }
            let mut rep = [0u64; 1];
            let (ri, _) = unsafe { e::ipc_get_msg(&mut rep) };
            let n = e::mi_length(ri) as usize;
            if n == 0 { break; }
            let status = rep[0];
            if status & (1u64 << 63) != 0 { break; }
            let got = (status as usize).min(want);
            if got == 0 { break; }
            unsafe {
                core::ptr::copy_nonoverlapping(self.win, out.as_mut_ptr().add(done), got);
            }
            done += got;
            if got < want { break; }
        }
        done
    }
}

static mut ROOTFS_HASH: u64 = 0;
static mut ROOTFS_LEN: u64 = 0;

#[cfg(target_arch = "riscv64")]
const IMAGE_VA: u64 = 0x3D_8000_0000;
#[cfg(not(target_arch = "riscv64"))]
const IMAGE_VA: u64 = 0x7000_0000_0000;
/// Contiguous VA for the BlobFs metadata cache arena (N x 2 MiB frames).
#[cfg(target_arch = "riscv64")]
const CACHE_VA: u64 = 0x3D_0000_0000;
#[cfg(not(target_arch = "riscv64"))]
const CACHE_VA: u64 = 0x7000_4000_0000;
const CACHE_FRAME_BYTES: u64 = 2 << 20;
const CACHE_FRAMES: usize = 4;
const IMAGE_MAX: usize = 256 << 20;

struct ImageSrv<F: easy_svc::fs::Lower> {
    fs: F,
    sess: fsd::FsSession,
}

impl<F: easy_svc::fs::Lower> Server for ImageSrv<F> {
    fn handle(&mut self, req: Request) -> session::Action {
        // Bulk data travels as a Frame capability (seL4 extra cap); the kernel
        // installs it into the server receive slot (req.cap(0)).
        let len = req.word(2) as usize;
        let rep = unsafe { self.sess.handle_frame(&mut self.fs, &req, len) };
        session::Action::Reply(rep)
    }
}

/// Backend used when the service has no usable rootfs (missing/invalid
/// CUBEIMG1 image or blob): every filesystem operation fails with ENOENT so
/// the server stays alive and clients get a clean error instead of the whole
/// VM halting on `e::exit` (issue #29).
struct BadFs;

impl easy_svc::fs::Lower for BadFs {
    fn stat(&mut self, _path: &[u8]) -> Result<(u8, u64), u32> { Err(easy_svc::errno::ENOENT) }
    fn read_at(&mut self, _path: &[u8], _off: usize, _out: &mut [u8]) -> Result<usize, u32> {
        Err(easy_svc::errno::ENOENT)
    }
    fn readlink(&mut self, _path: &[u8], _out: &mut [u8]) -> Result<usize, u32> {
        Err(easy_svc::errno::ENOENT)
    }
    fn readdir(&mut self, _path: &[u8], _out: &mut [u8]) -> Result<usize, u32> {
        Err(easy_svc::errno::ENOENT)
    }
}

fn serve_bad(ep: u64, reply: u64) -> ! {
    e::console_write(b"[imagefsd] no rootfs: serving ENOENT to every request (service stays alive)\n");
    session::serve(ep, reply, ImageSrv { fs: BadFs, sess: fsd::FsSession::new() })
}

fn parse_dec64(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &c in b {
        if c < b'0' || c > b'9' { break; }
        v = v.saturating_mul(10).saturating_add((c - b'0') as u64);
    }
    v
}

fn parse_hex64(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &c in b {
        let n = if c >= b'0' && c <= b'9' { c - b'0' }
                else if c >= b'a' && c <= b'f' { c - b'a' + 10 }
                else if c >= b'A' && c <= b'F' { c - b'A' + 10 } else { break };
        v = (v << 4) | n as u64;
    }
    v
}

#[allow(unreachable_code)]
fn main() -> ! {
    unsafe {
        let ep = startup::cap_slot(0).unwrap_or(0);
        let reply = startup::cap_slot(1).unwrap_or(0);
        let store_ep = startup::cap_slot(2).unwrap_or(0);
        let img = startup::cap_slot(3).unwrap_or(0);
        // cap[4..4+CACHE_FRAMES] = metadata cache arena frames (mapped
        // contiguously so BlobFs can build its entry/path/hash index there).
        let mut cache_ok = true;
        for i in 0..CACHE_FRAMES {
            let c = startup::cap_slot(4 + i).unwrap_or(0);
            if c == 0 { cache_ok = false; break; }
            let va = CACHE_VA + (i as u64) * CACHE_FRAME_BYTES;
            if easy_svc::caps::frame_map(c, e::SELF_VSPACE, va, e::CAP_READ_WRITE, 0).is_err() {
                cache_ok = false;
                break;
            }
        }
        // Rootfs descriptor from startup env: ROOTFS_HASH=<hex> (set by init
        // from the manifest v3 rootfs blob record).
        for i in 0..32 {
            let mut buf = [0u8; 128];
            let n = startup::env(i, &mut buf);
            if n == 0 { continue; }
            if let Some(rest) = buf[..n].strip_prefix(b"ROOTFS_HASH=") {
                let mut j = 0usize;
                while j < rest.len() && rest[j] != 0 { j += 1; }
                ROOTFS_HASH = parse_hex64(&rest[..j]);
            }
            if let Some(rest) = buf[..n].strip_prefix(b"ROOTFS_LEN=") {
                let mut j = 0usize;
                while j < rest.len() && rest[j] != 0 { j += 1; }
                ROOTFS_LEN = parse_dec64(&rest[..j]);
            }
        }
        if ep == 0 || reply == 0 {
            e::console_write(b"[imagefsd] missing caps\n");
            e::exit(1);
        }
        if ROOTFS_HASH != 0 && store_ep != 0 {
            // Disk-backed rootfs: read the CUBEIMG1 blob on demand from the
            // content store (no whole-image frame). The granted 2 MiB image
            // window (cap[3]) becomes the OP_GET_FRAME bulk transfer window.
            if img == 0 || easy_svc::caps::frame_map(img, e::SELF_VSPACE, BLOB_WIN_VA, e::CAP_READ_WRITE, 0).is_err() {
                e::console_write(b"[imagefsd] blob window map failed\n");
                return serve_bad(ep, reply);
            }
            let len = if ROOTFS_LEN != 0 { ROOTFS_LEN } else { u64::MAX };
            let blob = StoreBlob { ep: store_ep, frame: img, win: BLOB_WIN_VA as *mut u8 };
            let fs = if cache_ok {
                let arena: &'static mut [u8] = core::slice::from_raw_parts_mut(
                    CACHE_VA as *mut u8, CACHE_FRAMES * CACHE_FRAME_BYTES as usize);
                match imagefsd::BlobFs::new_cached(blob, len, arena) {
                    Some(f) => f,
                    None => { e::console_write(b"[imagefsd] bad disk rootfs\n"); return serve_bad(ep, reply); }
                }
            } else {
                match imagefsd::BlobFs::new(blob, len) {
                    Some(f) => f,
                    None => { e::console_write(b"[imagefsd] bad disk rootfs\n"); return serve_bad(ep, reply); }
                }
            };
            return session::serve(ep, reply, ImageSrv { fs, sess: fsd::FsSession::new() });
        }
        if img == 0 {
            e::console_write(b"[imagefsd] missing caps\n");
            return serve_bad(ep, reply);
        }
        let _ = easy_svc::caps::frame_map(img, e::SELF_VSPACE, IMAGE_VA, e::CAP_READ_WRITE, 0);
        let slice: &'static [u8] = core::slice::from_raw_parts(IMAGE_VA as *const u8, IMAGE_MAX);
        let fs = match imagefsd::ImageFs::new(slice) {
            Some(f) => f,
            None => { e::console_write(b"[imagefsd] bad CUBEIMG1 image\n"); return serve_bad(ep, reply); }
        };
        session::serve(ep, reply, ImageSrv { fs, sess: fsd::FsSession::new() })
    }
}

e::easy_entry!(main);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    e::console_write(b"[imagefsd] panic\n");
    e::exit(127)
}
