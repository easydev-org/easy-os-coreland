//! servman_rs — the easyos SERVICE MANAGER (P0-2): spawn-by-path + process table.
//!
//! This is the ring-3 "kernel of userland": it turns "spawn a program at a path
//! with argv/env" into a real process, using the VFS (for the image) and the
//! STARTUP CHANNEL (for argv/env), and it keeps a table of running children so
//! other services can ask "what is running".
//!
//! Cap layout (by kind+order):
//!   SharedPage#0 = VFS data page (SAME page as the fs server)
//!   SharedPage#1 = the startup page this manager fills + maps into children
//! Endpoints (by id): fs ep50/51 (client), servman ep90/91 (server).
//!
//! Uses libeasyrt's SharedPage + safe LE codecs (no raw pointers / unsafe).

#![no_std]
#![no_main]
#![deny(unsafe_code)] // enforced: no unsafe in this server (entry no_mangle excepted)

use libeasyrt as e;

const FS_REQ: u64 = 50;
const FS_REP: u64 = 51;
const SVC_REQ: u64 = 90;
const SVC_REP: u64 = 91;

// fs page layout (match the fs server)
const FS_P_PATH: usize = 1024;
const FS_P_TOKEN: usize = 1280;
const FS_P_CHUNK: usize = 1288;
const FS_P_DATA: usize = 512;
const ELF_BASE: usize = 1536; // assembled image lands here (one page)

// servman request page layout
const R_PATH: usize = 1024;
const R_ARGC: usize = 1280;
const R_ARGV: usize = 1288;
const R_BLOB: usize = 2048;

const MAX_CHILDREN: usize = 16;
const LS_ENTRY: usize = 48; // tid u64 + path[40]

const UP: u64 = 0x9001;
const DONE: u64 = 0x9003;
const BAD: u64 = 0x9BAD;

#[derive(Clone, Copy)]
struct Child { tid: usize, path: [u8; 40] }

#[allow(unsafe_code)] // scoped: only the #[no_mangle] entry symbol
#[no_mangle]
pub extern "C" fn _start() -> ! { server_main() }

fn server_main() -> ! {
    e::log(UP);

    let fs_slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
        Some(s) => s, None => { e::log(BAD); e::exit(1) }
    };
    let mut fs_page = match e::SharedPage::map(fs_slot, 4096) {
        Some(p) => p, None => { e::log(BAD); e::exit(1) }
    };

    let su_slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 1) {
        Some(s) => s, None => { e::log(BAD); e::exit(1) }
    };
    let mut su_page = match e::SharedPage::map(su_slot, 4096) {
        Some(p) => p, None => { e::log(BAD); e::exit(1) }
    };

    let mut kids: [Child; MAX_CHILDREN] = [Child { tid: 0, path: [0u8; 40] }; MAX_CHILDREN];
    let mut nkids = 0usize;

    loop {
        let req = e::recv(SVC_REQ) as i64;
        if req == -1 { break; }

        if req == -2 {
            // LS: dump {tid,path} table into the fs page (shared with caller).
            for i in 0..nkids {
                let d = i * LS_ENTRY;
                e::wr_u64(fs_page.as_mut_slice(), d, kids[i].tid as u64);
                for k in 0..40usize {
                    e::wr_u8(fs_page.as_mut_slice(), d + 8 + k, kids[i].path[k]);
                }
            }
            e::send(SVC_REP, nkids as u64);
            continue;
        }

        if req == -3 {
            // SPAWN(path, argv): load from VFS + fill startup + map into child.
            let path = e::rd_cstr(fs_page.as_slice(), R_PATH);
            // Copy path out so the mutable borrow of fs_page in spawn_by_path is free.
            let mut pbuf = [0u8; 256];
            let plen = core::cmp::min(path.len(), 255);
            pbuf[..plen].copy_from_slice(&path[..plen]);
            let tid = match spawn_by_path(&mut fs_page, &mut su_page, &pbuf[..plen], nkids as u64) {
                Some(t) => t,
                None => { e::send(SVC_REP, 0); continue; }
            };
            if nkids < MAX_CHILDREN {
                let mut p = [0u8; 40];
                let nb = core::cmp::min(plen, 39);
                let mut k = 0; while k < nb { p[k] = pbuf[k]; k += 1; }
                kids[nkids] = Child { tid, path: p };
                nkids += 1;
            }
            e::send(SVC_REP, tid as u64);
            continue;
        }

        e::send(SVC_REP, 0);
    }
    e::log(DONE);
    e::exit(0)
}

/// Load `path` from VFS into the fs page (ELF_BASE), fill the startup page with
/// argv, spawn, and map the startup page into the child. Returns child tid.
fn spawn_by_path(fp: &mut e::SharedPage, sp: &mut e::SharedPage, path: &[u8], _serial: u64) -> Option<usize> {
    // 1) PATH_OPEN
    e::wr_cstr(fp.as_mut_slice(), FS_P_PATH, path);
    e::send(FS_REQ, 0u64.wrapping_sub(10));
    let rep = e::recv(FS_REP);
    let len = (rep >> 16) as usize;
    let tok = rep & 0xffff;
    if tok == 0 || len == 0 || len > (4096 - ELF_BASE) { return None; }

    // 2) READ_CHUNK loop into ELF_BASE
    let mut off = 0usize; let mut chunk = 0usize;
    while off < len {
        e::wr_u64(fp.as_mut_slice(), FS_P_TOKEN, tok);
        e::wr_u64(fp.as_mut_slice(), FS_P_CHUNK, chunk as u64);
        e::send(FS_REQ, 0u64.wrapping_sub(11));
        let got = e::recv(FS_REP) as usize;
        if got == 0 { break; }
        let cnt = core::cmp::min(got, len - off);
        // src page[P_DATA..] -> dst page[ELF_BASE..]; copy high->low (overlap-safe).
        let mut k = cnt;
        while k > 0 {
            k -= 1;
            let b = e::rd_u8(fp.as_slice(), FS_P_DATA + k);
            e::wr_u8(fp.as_mut_slice(), ELF_BASE + off + k, b);
        }
        off += cnt; chunk += (cnt + 511) / 512;
    }
    if off != len { return None; }
    // Snapshot the image before fill_startup mutates the (different) startup page.
    let mut image = [0u8; 4096];
    let plen = core::cmp::min(len, image.len());
    image[..plen].copy_from_slice(&fp.as_slice()[ELF_BASE..ELF_BASE + plen]);
    let elf = &image[..plen];

    // 3) Fill startup page with argv from the request page blob.
    let argc = e::rd_u64(fp.as_slice(), R_ARGC) as usize;
    let mut argv: [[u8; 64]; 8] = [[0u8; 64]; 8];
    let mut argv_lens = [0usize; 8];
    let na = core::cmp::min(argc, 8);
    for i in 0..na {
        let hdr = R_ARGV + i * 16;
        let boff = e::rd_u64(fp.as_slice(), hdr) as usize;
        let blen = e::rd_u64(fp.as_slice(), hdr + 8) as usize;
        let nb = core::cmp::min(blen, 64);
        let mut k = 0; while k < nb { argv[i][k] = e::rd_u8(fp.as_slice(), R_BLOB + boff + k); k += 1; }
        argv_lens[i] = nb;
    }
    let mut argv_slices: [&[u8]; 8] = [&[]; 8];
    let mut i = 0; while i < na { argv_slices[i] = &argv[i][..argv_lens[i]]; i += 1; }
    let used = e::fill_startup(sp.as_mut_slice().as_mut_ptr(), &argv_slices[..na], &[], &[]);
    if used.is_none() { return None; }

    // 4) spawn
    let tid = e::spawn(elf)?;

    // 5) map startup page into child at STARTUP_VA
    let su_slot = e::find_cap_nth(e::CAP_SHAREDPAGE, 1)?;
    let _ = e::map_into(tid, su_slot, e::STARTUP_VA);

    Some(tid)
}
