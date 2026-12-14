//! servman_rs — the easyos SERVICE MANAGER (P0-2): spawn-by-path + process table.
//!
//! This is the ring-3 "kernel of userland": it turns "spawn a program at a path
//! with argv/env" into a real process, using the VFS (for the image) and the
//! STARTUP CHANNEL (for argv/env), and it keeps a table of running children so
//! other services can ask "what is running". It replaces the ad-hoc pattern of
//! each parent loading an ELF and calling spawn() itself.
//!
//! Cap layout (by kind+order):
//!   SharedPage#0 = VFS data page (SAME page as the easyfs server)
//!   SharedPage#1 = the startup page this manager fills + maps into children
//! Endpoints (by id): fs ep50/51 (client), servman ep90/91 (server).
//!
//! Servman protocol on ep90 (req) / ep91 (reply), shared page = #0:
//!   req == -1  : stop
//!   req == -2  : LS -> reply = child count; page[i*48] = {tid u64, path[40]}
//!   req >= 0   : SPAWN path index `req` from a preloaded request list?  (see below)
//!
//! Spawn request form (req == -3): the caller writes into page:
//!   page[1024..]   path (NUL-terminated)
//!   page[1280]     argc (u64)
//!   page[1288+..]  argv {off,len} table pointing into page[2048..] blob
//! Reply = child tid (or 0 on failure). The manager loads the ELF from VFS, fills
//! the startup page with argv/env, spawns, maps the startup page into the child at
//! STARTUP_VA, records the child in its table, and returns the tid.
//!
//! NOTE: iretq carries no args; the child reads argv/env from STARTUP_VA. This is
//! the mechanism that makes "spawn(path, argv, env)" actually deliver parameters.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

const FS_REQ: u64 = 50;
const FS_REP: u64 = 51;
const SVC_REQ: u64 = 90;
const SVC_REP: u64 = 91;

// fs page layout (match easyfs_rs)
const FS_P_PATH: usize = 1024;
const FS_P_TOKEN: usize = 1280;
const FS_P_CHUNK: usize = 1288;
const FS_P_DATA: usize = 512;
const ELF_BASE: usize = 1536; // assembled image lands here (one page, <= ~2.4KB)

// servman request page layout
const R_PATH: usize = 1024;
const R_ARGC: usize = 1280;
const R_ARGV: usize = 1288; // {off,len} table -> blob at 2048
const R_BLOB: usize = 2048;

const MAX_CHILDREN: usize = 16;
const LS_ENTRY: usize = 48; // tid u64 + path[40]

const UP: u64 = 0x9001;
const DONE: u64 = 0x9003;
const BAD: u64 = 0x9BAD;

#[inline]
fn wr64(p: *mut u8, off: usize, v: u64) {
    let mut x = v;
    for i in 0..8usize { unsafe { *p.add(off + i) = (x & 0xff) as u8; } x >>= 8; }
}
#[inline]
fn rd64(p: *const u8, off: usize) -> u64 {
    let mut v = 0u64; let mut i = 7i32;
    while i >= 0 { v = (v << 8) | unsafe { *p.add(off + i as usize) } as u64; i -= 1; }
    v
}

#[derive(Clone, Copy)]
struct Child { tid: usize, path: [u8; 40] }

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);

    let fs_slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
        Some(s) => s, None => { e::log(BAD); e::exit(1) }
    };
    let fs_page = match e::map_shared(fs_slot) {
        Some(v) => v, None => { e::log(BAD); e::exit(1) }
    };
    let fpg = fs_page as *mut u8;

    let su_slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 1) {
        Some(s) => s, None => { e::log(BAD); e::exit(1) }
    };
    let su_page = match e::map_shared(su_slot) {
        Some(v) => v, None => { e::log(BAD); e::exit(1) }
    };
    let spg = su_page as *mut u8;

    let mut kids: [Child; MAX_CHILDREN] = [Child { tid: 0, path: [0u8; 40] }; MAX_CHILDREN];
    let mut nkids = 0usize;

    loop {
        let req = e::recv(SVC_REQ) as i64;
        if req == -1 { break; }

        if req == -2 {
            // LS: dump {tid,path} table into the fs page (shared with caller).
            for i in 0..nkids {
                let d = unsafe { fpg.add(i * LS_ENTRY) };
                wr64(d, 0, kids[i].tid as u64);
                for k in 0..40usize { unsafe { *d.add(8 + k) = kids[i].path[k]; } }
            }
            e::send(SVC_REP, nkids as u64);
            continue;
        }

        if req == -3 {
            // SPAWN(path, argv): load from VFS + fill startup + map into child.
            let mut plen = 0usize;
            while plen < 255 && unsafe { *fpg.add(R_PATH + plen) } != 0 { plen += 1; }
            let path = unsafe { core::slice::from_raw_parts(fpg.add(R_PATH), plen) };
            let tid = match spawn_by_path(fpg, spg, path, nkids as u64) {
                Some(t) => t,
                None => { e::send(SVC_REP, 0); continue; }
            };
            if nkids < MAX_CHILDREN {
                let mut p = [0u8; 40];
                let nb = core::cmp::min(plen, 39);
                let mut k = 0; while k < nb { p[k] = path[k]; k += 1; }
                kids[nkids] = Child { tid, path: p };
                nkids += 1;
            }
            e::send(SVC_REP, tid as u64);
            continue;
        }

        e::send(SVC_REP, 0);
    }
    e::send(FS_REQ, u64::MAX); // stop fs? (no — leave fs running); harmless marker
    e::log(DONE);
    e::exit(0)
}

/// Load `path` from the VFS into the fs page (ELF_BASE), fill the startup page with
/// argv (copied from the request blob), spawn, and MAP the startup page into the
/// child at STARTUP_VA. Returns child tid or None.
fn spawn_by_path(fpg: *mut u8, spg: *mut u8, path: &[u8], _serial: u64) -> Option<usize> {
    // 1) PATH_OPEN
    for i in 0..path.len() { unsafe { *fpg.add(FS_P_PATH + i) = path[i]; } }
    unsafe { *fpg.add(FS_P_PATH + path.len()) = 0; }
    e::send(FS_REQ, 0u64.wrapping_sub(10));
    let rep = e::recv(FS_REP);
    let len = (rep >> 16) as usize;
    let tok = rep & 0xffff;
    if tok == 0 || len == 0 || len > (4096 - ELF_BASE) { return None; }

    // 2) READ_CHUNK loop into ELF_BASE
    let mut off = 0usize; let mut chunk = 0usize;
    while off < len {
        wr64(fpg, FS_P_TOKEN, tok);
        wr64(fpg, FS_P_CHUNK, chunk as u64);
        e::send(FS_REQ, 0u64.wrapping_sub(11));
        let got = e::recv(FS_REP) as usize;
        if got == 0 { break; }
        let cnt = core::cmp::min(got, len - off);
        for k in 0..cnt { let b = unsafe { *fpg.add(FS_P_DATA + k) }; unsafe { *fpg.add(ELF_BASE + off + k) = b; } }
        off += cnt; chunk += 1;
    }
    if off != len { return None; }
    let elf = unsafe { core::slice::from_raw_parts(fpg.add(ELF_BASE), len) };

    // 3) Fill startup page with argv (argv table in request page at R_ARGV, blob
    //    at R_BLOB). We copy each argv into a small stack buf then fill_startup.
    let argc = rd64(fpg, R_ARGC) as usize;
    let mut argv: [[u8; 64]; 8] = [[0u8; 64]; 8];
    let mut argv_lens = [0usize; 8];
    let na = core::cmp::min(argc, 8);
    for i in 0..na {
        let hdr = R_ARGV + i * 16;
        let boff = rd64(fpg, hdr) as usize;     // offset within blob
        let blen = rd64(fpg, hdr + 8) as usize;
        let nb = core::cmp::min(blen, 64);
        let mut k = 0; while k < nb { argv[i][k] = unsafe { *fpg.add(R_BLOB + boff + k) }; k += 1; }
        argv_lens[i] = nb;
    }
    // Build immutable slices only after all buffers are filled (avoids borrow clash).
    let mut argv_slices: [&[u8]; 8] = [&[]; 8];
    let mut i = 0; while i < na { argv_slices[i] = &argv[i][..argv_lens[i]]; i += 1; }
    let used = e::fill_startup(spg, &argv_slices[..na], &[], &[]);
    if used.is_none() { return None; }

    // 4) spawn
    let tid = e::spawn(elf)?;

    // 5) map startup page into child at STARTUP_VA
    let su_slot = e::find_cap_nth(e::CAP_SHAREDPAGE, 1)?;
    let _ = e::map_into(tid, su_slot, e::STARTUP_VA);

    Some(tid)
}
