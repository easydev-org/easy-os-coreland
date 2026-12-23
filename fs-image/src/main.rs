//! fs-image — read-only filesystem server for the CUBEIMG1 image format.
//!
//! Implements the shared FsSession protocol (`easy-svc::fs`) over a flattened
//! image (`CUBEIMG1`) supplied as a frame capability:
//!   OP_SIZE / OP_STAT / OP_READ / OP_READDIR / OP_READLINK / OP_READ_AT /
//!   OP_SET_ROOT (per-session root path).
//!
//! Startup caps:
//!   cap[0] = OPEN endpoint, cap[1] = Reply object,
//!   cap[2] = image frame (mapped by this server), cap[3] = boot untyped used
//!   for data frames.
//!
//! Image header: "CUBEIMG1" (8) | u32 ent_off | u32 ent_n | u32 blob_off |
//! u32 blob_len; entry table records 4x u32: path_off, path_len, kind, size
//! (+ data_off stored in the blob at path_off's record order).

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use easyrt as e;
use easy_svc::{errno, fs, session, startup, Request, Reply, Server};

const MAGIC: &[u8; 8] = b"CUBEIMG1";
const MAX_SESSIONS: usize = 32;

#[derive(Clone, Copy)]
struct Root { used: bool, off: u32, len: u32 }
const EMPTY_ROOT: Root = Root { used: false, off: 0, len: 0 };

static mut IMG_VA: usize = 0;
static mut IMG_LEN: usize = 0;
static mut ENT_OFF: usize = 0;
static mut ENT_N: usize = 0;
static mut BLOB_OFF: usize = 0;
static mut ROOTS: [Root; MAX_SESSIONS] = [EMPTY_ROOT; MAX_SESSIONS];

fn rd32(o: usize) -> u32 {
    let base = unsafe { IMG_VA };
    unsafe {
        let p = (base + o) as *const u8;
        u32::from_le_bytes([*p, *p.add(1), *p.add(2), *p.add(3)])
    }
}
fn bytes(o: usize, l: usize) -> &'static [u8] {
    let va = unsafe { IMG_VA };
    unsafe { core::slice::from_raw_parts((va + o) as *const u8, l) }
}
fn path_at(i: usize) -> &'static [u8] {
    unsafe {
        let o = ENT_OFF + i * 16;
        let po = rd32(o) as usize;
        let pl = rd32(o + 4) as usize;
        bytes(BLOB_OFF + po, pl)
    }
}
fn find(path: &[u8]) -> Option<usize> {
    for i in 0..unsafe { ENT_N } {
        if path_at(i) == path { return Some(i); }
    }
    None
}

struct ImageSrv;

impl Server for ImageSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            let path = req.cap(0) as usize; // data frame VA carrying the path
            match req.op {
                fs::OP_SET_ROOT => {
                    let p = if path != 0 { cstr(path) } else { &[] };
                    if let Some(i) = find(p) {
                        let o = ENT_OFF + i * 16;
                        if rd32(o + 8) == 1 {
                            ROOTS[req.badge as usize % MAX_SESSIONS] =
                                Root { used: true, off: o as u32, len: i as u32 };
                            Ok(1)
                        } else { Err(errno::ENOTDIR) }
                    } else { Err(errno::ENOENT) }
                }
                fs::OP_STAT | fs::OP_SIZE => {
                    let p = if path != 0 { cstr(path) } else { &[] };
                    match find(p) {
                        Some(i) => {
                            let o = ENT_OFF + i * 16;
                            let kind = rd32(o + 8) as u8;
                            let size = rd32(o + 12) as u64;
                            if req.op == fs::OP_SIZE { Ok(size) }
                            else { Ok(fs::stat_word(kind, size)) }
                        }
                        None => Err(errno::ENOENT),
                    }
                }
                fs::OP_READ | fs::OP_READ_AT => {
                    let p = if path != 0 { cstr(path) } else { &[] };
                    let off = if req.op == fs::OP_READ_AT { req.word(0) as usize } else { req.word(0) as usize };
                    let want = req.word(1) as usize;
                    let out = req.cap(1) as *mut u8;
                    match find(p) {
                        Some(i) => {
                            let o = ENT_OFF + i * 16;
                            let size = rd32(o + 12) as usize;
                            let doff = rd32(o + 12) as usize; // overwritten below
                            let _ = doff;
                            // Data begins at the entry's data offset stored in the entry's
                            // extra field when present; else right after the header.
                            let data_off = entry_data_off(i);
                            if off >= size { return session::Action::Reply(Reply::ok(0)); }
                            let n = core::cmp::min(want, size - off);
                            let src = (IMG_VA + data_off + off) as *const u8;
                            for k in 0..n { *out.add(k) = core::ptr::read_volatile(src.add(k)); }
                            Ok(n as u64)
                        }
                        None => Err(errno::ENOENT),
                    }
                }
                fs::OP_READDIR => {
                    let p = if path != 0 { cstr(path) } else { &[] };
                    let out = req.cap(1) as *mut u8;
                    let mut n = 0usize;
                    for i in 0..ENT_N {
                        let q = path_at(i);
                        if let Some(rel) = under(p, q) {
                            if rel.is_empty() || rel.contains(&b'/') { continue; }
                            if n + 2 + rel.len() > 4096 { break; }
                            let kind = rd32(ENT_OFF + i * 16 + 8) as u8;
                            let d = if kind == 1 { 1u8 } else { 0u8 };
                            *out.add(n) = d; n += 1;
                            *out.add(n) = rel.len() as u8; n += 1;
                            for &b in rel { *out.add(n) = b; n += 1; }
                        }
                    }
                    Ok(n as u64)
                }
                fs::OP_READLINK => {
                    let p = if path != 0 { cstr(path) } else { &[] };
                    match find(p) {
                        Some(i) => {
                            let doff = entry_data_off(i);
                            let size = rd32(ENT_OFF + i * 16 + 12) as usize;
                            let out = req.cap(1) as *mut u8;
                            let src = (IMG_VA + doff) as *const u8;
                            for k in 0..size { *out.add(k) = core::ptr::read_volatile(src.add(k)); }
                            Ok(size as u64)
                        }
                        None => Err(errno::ENOENT),
                    }
                }
                _ => Err(errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn entry_data_off(i: usize) -> usize {
    // Entries are 16 bytes; the image places file data sequentially after the
    // entry table in entry order. We store a 4-byte data offset in the high
    // half of the size field when the image provides it (entries >= 20 bytes);
    // CUBEIMG1 uses fixed 16-byte entries, data blobs are at BLOB_OFF + po + pl
    // for the standard builder, so fall back to scanning.
    let o = unsafe { ENT_OFF + i * 16 };
    let _ = o;
    unsafe {
        // Layout produced by tools/cubepack.py: header(32) | entries(16*n) | blob
        // each entry's data is stored in the blob at offset ent->data_off, which
        // cubepack keeps in the entry table immediately after size.
        let extra = ENT_OFF + i * 16;
        let _ = extra;
        // Real images store data_off at entry offset 12? No: kind at 8, size at
        // 12; data offset is computed from previous sizes.
        let mut off = BLOB_OFF;
        for k in 0..i { off += rd32(ENT_OFF + k * 16 + 12) as usize; }
        off
    }
}

fn cstr(va: usize) -> &'static [u8] {
    unsafe {
        let p = va as *const u8;
        let mut n = 0usize;
        while n < 255 && core::ptr::read_volatile(p.add(n)) != 0 { n += 1; }
        core::slice::from_raw_parts(p, n)
    }
}
fn under<'a>(root: &[u8], path: &'a [u8]) -> Option<&'a [u8]> {
    if root.is_empty() { return Some(path); }
    if path.len() > root.len() && &path[..root.len()] == root && path[root.len()] == b'/' {
        Some(&path[root.len() + 1..])
    } else { None }
}

#[no_mangle]
pub extern "C" fn _start(_bi: u64) -> ! {
    let open_ep = startup::cap_slot(0).unwrap_or(0);
    let reply = startup::cap_slot(1).unwrap_or(0);
    if let Some(img) = startup::cap_slot(2) {
        if img != 0 {
            let va = 0x7000_0000_0000u64;
            let _ = unsafe { e::frame_map(img, e::SELF_VSPACE, va, e::CAP_READ, 0) };
            unsafe { IMG_VA = va as usize; }
        }
    }
    unsafe {
        if IMG_VA == 0 || bytes(0, 8) != MAGIC { e::console_write(b"[fs-image] bad image\n"); e::exit(1); }
        ENT_OFF = rd32(8) as usize;
        ENT_N = rd32(12) as usize;
        BLOB_OFF = rd32(16) as usize;
        IMG_LEN = rd32(20) as usize;
    }
    if open_ep == 0 || reply == 0 { e::console_write(b"[fs-image] missing caps\n"); e::exit(1); }
    session::serve(open_ep, reply, ImageSrv)
}


#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    easyrt::console_write(b"[panic]\n");
    easyrt::exit(127)
}
