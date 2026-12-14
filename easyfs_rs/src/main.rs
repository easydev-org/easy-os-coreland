//! Disk-backed filesystem server, ring 3, safe Rust — `easyfs` (v3).
//!
//! On-disk layout (see `tools/mkfs.py`):
//!   sectors 0..T: superblock + file table, possibly spanning MULTIPLE sectors
//!     [0:8]   magic "EASYFS03" (v1="EASYFS01", v2="EASYFS02")
//!     [8:16]  entry count (u64 LE)
//!     [16:]   entries, 64 bytes each: name[48], data_sector(u64)@48, length(u64)@56
//!             length bit63 = directory flag (a dir has len 0 and this bit set)
//!   file data laid sequentially from sector T+1.
//!
//! v3 adds a real multi-sector table (no 7-file cap) and directories (entries whose
//! name is a directory path; `mkdir` adds one, `readdir` lists children). Paths stay
//! full ("/bin/x"); a directory is just an entry with the dir bit, and readdir
//! returns the immediate children of a prefix — real directory behaviour without an
//! inode tree, and wire-compatible with the v2 requests.
//!
//! fs IPC protocol on ep50 (req) / ep51 (reply), SharedPage#0 = data page:
//!   req >= 0    legacy: cat file <req> (index) -> reply length; page[0..len], name@1024.
//!   req == -2   ls: reply = file count; page[i*40] = name[32]+length(u64)
//!   req == -3   mount: reply 1; page[0..]="easyfs", page[16..24]=count
//!   req == -1   stop
//!   req == -10  PATH_OPEN: path at page[1024]; reply = (len<<16)|token (dir: len=0, dir bit set in reply bit63)
//!   req == -11  READ_CHUNK: token@page[1280], chunk@page[1288]; reply n; data at page[512]
//!   req == -12  OPEN: path@1024, flags@1296 (bit0 create, bit1 trunc); reply (len<<16)|token
//!   req == -13  WRITE_CHUNK: token@1280, chunk@1288, payload@1536; reply CHUNK written
//!   req == -14  MKDIR: path@1024; reply 1 ok / 0 fail
//!   req == -15  READDIR: path@1024; reply = child count; page[0..] = child name[48] each
//!   req == -16  UNLINK: path@1024; reply 1 ok / 0 fail
//!   req == -17  STAT: path@1024; reply = (1<<63 | size) if found, 0 if missing;
//!               page[0..8] = size, page[8] = flags (1=dir, 2=file).
//!   OPEN flags: bit0=create, bit1=trunc, bit2=append (returns size; append by
//!               writing from chunk=size/512).
//!
//! Cap discovery by kind+order: SharedPage#0 = fs data page.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

const REQ_EP: u64 = 50;
const REP_EP: u64 = 51;
const DRV_REQ: u64 = 60;
const DRV_REP: u64 = 61;

const DIR_ENTRY: usize = 40;
const NAME_OFF: usize = 1024;
const MAX_FILES: usize = 64;

const NAME_FIELD: usize = 48;
const DSEC_OFF: usize = 48;
const LEN_OFF: usize = 56;
const ENTRY: usize = 64;
const TABLE_OFF: usize = 16;
const DIR_BIT: u64 = 1 << 63;

const P_PATH: usize = 1024;
const P_TOKEN: usize = 1280;
const P_CHUNK: usize = 1288;
const P_FLAGS: usize = 1296;
const P_DATA: usize = 512;
const P_WDATA: usize = 1536;
const CHUNK: usize = 512;

const FLAG_CREATE: u64 = 1 << 0;
const FLAG_TRUNC: u64 = 1 << 1;
const FLAG_APPEND: u64 = 1 << 2;

const UP: u64 = 0x7001;
const PARSED: u64 = 0x7002;
const DONE: u64 = 0x7003;
const BAD: u64 = 0x7BAD;

#[inline]
fn rd64(p: *const u8) -> u64 {
    let mut v = 0u64;
    let mut i = 7i32;
    while i >= 0 {
        v = (v << 8) | unsafe { *p.add(i as usize) } as u64;
        i -= 1;
    }
    v
}
#[inline]
fn wr64(p: *mut u8, v: u64) {
    let mut x = v;
    for i in 0..8usize {
        unsafe { *p.add(i) = (x & 0xff) as u8; }
        x >>= 8;
    }
}

#[derive(Clone, Copy)]
struct Entry {
    data_sector: u64,
    length: u64, // bit63 = dir flag
    name: [u8; NAME_FIELD],
}

impl Entry {
    fn name_bytes(&self) -> &[u8] {
        let mut n = 0usize;
        while n < NAME_FIELD && self.name[n] != 0 {
            n += 1;
        }
        &self.name[..n]
    }
    fn is_dir(&self) -> bool { self.length & DIR_BIT != 0 }
    fn size(&self) -> u64 { self.length & !DIR_BIT }
}

fn drv_read(sector: u64, slot: u64) -> u64 {
    e::send(DRV_REQ, sector * 8 + slot);
    e::recv(DRV_REP)
}
fn drv_write(sector: u64, slot: u64) -> u64 {
    e::send(DRV_REQ, (-(((sector * 8 + slot) as i64) + 2)) as u64);
    e::recv(DRV_REP)
}

/// One past the last data sector used by any file entry (dirs use none).
fn high_water(count: usize, ents: &[Entry; MAX_FILES]) -> u64 {
    let mut hi = 1u64;
    let mut i = 0usize;
    while i < count {
        if !ents[i].is_dir() {
            let end = ents[i].data_sector + (ents[i].size() + 511) / 512;
            if end > hi { hi = end; }
        }
        i += 1;
    }
    hi
}

/// Persist the WHOLE table across as many sectors as it needs. Each target sector
/// is built directly in pg[0..512] from `ents[]` and written via the blk driver
/// (no double buffer needed: the authoritative copy is the Rust array).
fn flush_table(pg: *mut u8, count: usize, ents: &[Entry; MAX_FILES]) -> bool {
    let total = TABLE_OFF + count * ENTRY;
    let nsec = (total + 511) / 512;
    let mut s = 0usize;
    while s < nsec {
        unsafe { core::ptr::write_bytes(pg, 0, 512) };
        if s == 0 {
            unsafe { core::ptr::copy_nonoverlapping(b"EASYFS03".as_ptr(), pg, 8) };
            wr64(unsafe { pg.add(8) }, count as u64);
        }
        // Place every entry whose bytes fall in this sector.
        let mut i = 0usize;
        while i < count {
            let eoff = TABLE_OFF + i * ENTRY;
            let esec = eoff / 512;
            let ewithin = eoff % 512;
            if esec == s {
                let e = &ents[i];
                unsafe { core::ptr::copy_nonoverlapping(e.name.as_ptr(), pg.add(ewithin), NAME_FIELD) };
                wr64(unsafe { pg.add(ewithin + DSEC_OFF) }, e.data_sector);
                wr64(unsafe { pg.add(ewithin + LEN_OFF) }, e.length);
            }
            i += 1;
        }
        if drv_write(s as u64, 0) != 0 {
            return false;
        }
        s += 1;
    }
    true
}

/// Read on-disk table entry `i` (across sectors) into ents[i].
fn read_entry(pg: *mut u8, i: usize, ents: &mut [Entry; MAX_FILES]) -> bool {
    let byte_off = TABLE_OFF + i * ENTRY;
    let sector = (byte_off / 512) as u64;
    let within = byte_off % 512;
    if drv_read(sector, 0) != 0 {
        return false;
    }
    let ep = unsafe { pg.add(within) };
    let mut name = [0u8; NAME_FIELD];
    for k in 0..NAME_FIELD {
        name[k] = unsafe { *ep.add(k) };
    }
    ents[i] = Entry {
        data_sector: rd64(unsafe { ep.add(DSEC_OFF) }),
        length: rd64(unsafe { ep.add(LEN_OFF) }),
        name,
    };
    true
}

fn lookup(count: usize, ents: &[Entry; MAX_FILES], path: &[u8]) -> usize {
    let mut i = 0usize;
    while i < count {
        if ents[i].name_bytes() == path {
            return i + 1;
        }
        i += 1;
    }
    0
}

/// True if `parent` is a strict prefix of `child` followed by '/'.
fn is_child(parent: &[u8], child: &[u8]) -> bool {
    if parent.len() >= child.len() { return false; }
    if &child[..parent.len()] != parent { return false; }
    child[parent.len()] == b'/'
}

fn read_path(pg: *mut u8) -> &'static [u8] {
    let mut plen = 0usize;
    while plen < 255 && unsafe { *pg.add(P_PATH + plen) } != 0 { plen += 1; }
    unsafe { core::slice::from_raw_parts(pg.add(P_PATH), plen) }
}

fn create_entry(path: &[u8], dir: bool, count: &mut usize, ents: &mut [Entry; MAX_FILES]) -> usize {
    if *count >= MAX_FILES { return 0; }
    let dsec = high_water(*count, ents);
    let mut name = [0u8; NAME_FIELD];
    let nb = core::cmp::min(path.len(), NAME_FIELD - 1);
    for k in 0..nb { name[k] = path[k]; }
    let len = if dir { DIR_BIT } else { 0 };
    ents[*count] = Entry { data_sector: dsec, length: len, name };
    *count += 1;
    *count
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);

    let page_slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
        Some(s) => s, None => { e::log(BAD); e::exit(1); }
    };
    let page = match e::map_shared(page_slot) {
        Some(p) => p, None => { e::log(BAD); e::exit(1); }
    };
    let pg = page as *mut u8;

    if drv_read(0, 0) != 0 { e::log(BAD); e::exit(1); }
    let magic = unsafe { core::slice::from_raw_parts(pg, 8) };
    let v3 = magic == b"EASYFS03";
    let v2 = magic == b"EASYFS02";
    let v1 = magic == b"EASYFS01";
    if !v3 && !v2 && !v1 { e::log(BAD); e::exit(1); }
    let mut count = rd64(unsafe { pg.add(8) }) as usize;
    if count > MAX_FILES { count = MAX_FILES; }

    let mut ents = [Entry { data_sector: 0, length: 0, name: [0u8; NAME_FIELD] }; MAX_FILES];

    if v3 || v2 {
        if drv_read(0, 0) != 0 { e::log(BAD); e::exit(1); }
        // v2 entries used length without the dir bit; read as-is.
        for i in 0..count {
            if !read_entry(pg, i, &mut ents) { e::log(0x7B00 | i as u64); e::exit(1); }
        }
    } else {
        // v1 geometry.
        if drv_read(0, 0) != 0 { e::log(BAD); e::exit(1); }
        for i in 0..count {
            let ep = unsafe { pg.add(16 + i * 64) };
            let mut name = [0u8; NAME_FIELD];
            for k in 0..32 { name[k] = unsafe { *ep.add(k) }; }
            ents[i] = Entry { data_sector: rd64(unsafe { ep.add(32) }), length: rd64(unsafe { ep.add(40) }), name };
        }
    }
    e::log(PARSED);
    e::log(0x7100 + count as u64);

    loop {
        let req = e::recv(REQ_EP) as i64;
        if req == -1 { break; }

        if req == -10 {
            // PATH_OPEN -> (size<<16)|token; dir => bit63 set in reply.
            let path = read_path(pg);
            let tok = lookup(count, &ents, path);
            if tok == 0 { e::send(REP_EP, 0); }
            else {
                let e = ents[tok - 1];
                // Full size in bits 16..62 (files < 2^47). Do NOT mask to 15 bits:
                // that silently truncated any file > 32 KiB at the VFS layer.
                let sz = e.size();
                let dirmark = if e.is_dir() { DIR_BIT } else { 0 };
                e::send(REP_EP, (sz << 16) | (tok as u64 & 0xffff) | dirmark);
            }
            continue;
        }
        if req == -12 {
            // OPEN (create/truncate) -> (size<<16)|token.
            let path = read_path(pg);
            let flags = rd64(unsafe { pg.add(P_FLAGS) });
            let mut tok = lookup(count, &ents, path);
            if tok == 0 {
                if flags & FLAG_CREATE == 0 { e::send(REP_EP, 0); continue; }
                tok = create_entry(path, false, &mut count, &mut ents);
                if tok == 0 { e::send(REP_EP, 0); continue; }
                if !flush_table(pg, count, &ents) { e::send(REP_EP, 0); continue; }
            } else if flags & FLAG_TRUNC != 0 {
                ents[tok - 1].length = 0;
                if !flush_table(pg, count, &ents) { e::send(REP_EP, 0); continue; }
            }
            let len = ents[tok - 1].size();
            e::send(REP_EP, (len << 16) | (tok as u64 & 0xffff));
            continue;
        }
        if req == -14 {
            // MKDIR
            let path = read_path(pg);
            let tok = lookup(count, &ents, path);
            let ok = if tok != 0 {
                ents[tok - 1].is_dir()
            } else {
                let t = create_entry(path, true, &mut count, &mut ents);
                t != 0 && flush_table(pg, count, &ents)
            };
            e::send(REP_EP, if ok { 1 } else { 0 });
            continue;
        }
        if req == -15 {
            // READDIR: immediate children of a dir path -> count; page[0..] = name[48] each.
            let path = read_path(pg);
            let mut n = 0usize;
            let mut i = 0usize;
            while i < count && n < 64 {
                let e = ents[i];
                if is_child(path, e.name_bytes()) {
                    let d = unsafe { pg.add(n * NAME_FIELD) };
                    for k in 0..NAME_FIELD { unsafe { *d.add(k) = e.name[k]; } }
                    n += 1;
                }
                i += 1;
            }
            e::send(REP_EP, n as u64);
            continue;
        }
        if req == -16 {
            // UNLINK
            let path = read_path(pg);
            let tok = lookup(count, &ents, path);
            if tok == 0 { e::send(REP_EP, 0); continue; }
            let mut i = tok - 1;
            while i + 1 < count { ents[i] = ents[i + 1]; i += 1; }
            count -= 1;
            e::send(REP_EP, if flush_table(pg, count, &ents) { 1 } else { 0 });
            continue;
        }
        if req == -17 {
            // STAT: reply = size (low bits) with a found marker; also write size+flags
            // to page for callers that want detail. Missing => reply 0.
            let path = read_path(pg);
            let tok = lookup(count, &ents, path);
            if tok == 0 {
                e::send(REP_EP, 0);
            } else {
                let e = ents[tok - 1];
                let sz = e.size();
                let isdir = e.is_dir();
                // detail in page[0..16]
                for k in 0..8 { unsafe { *pg.add(k) = ((sz >> (8 * k)) & 0xff) as u8; } }
                unsafe { *pg.add(8) = if isdir { 1 } else { 2 }; }
                // reply: bit63 set = found, bits 0..47 = size (bounded)
                let rz = (sz & 0x7fff_ffff_ffff) | (1u64 << 63);
                e::send(REP_EP, rz);
            }
            continue;
        }
        if req == -13 {
            let tok = rd64(unsafe { pg.add(P_TOKEN) }) as usize;
            let chunk = rd64(unsafe { pg.add(P_CHUNK) }) as usize;
            if tok == 0 || tok > count || ents[tok - 1].is_dir() { e::send(REP_EP, 0); continue; }
            let off = chunk * CHUNK;
            let sector = ents[tok - 1].data_sector + (off / 512) as u64;
            for k in 0..CHUNK { unsafe { *pg.add(k) = *pg.add(P_WDATA + k) }; }
            if drv_write(sector, 0) != 0 { e::send(REP_EP, 0); continue; }
            let newlen = (off + CHUNK) as u64;
            if newlen > ents[tok - 1].size() {
                ents[tok - 1].length = newlen;
                if !flush_table(pg, count, &ents) { e::send(REP_EP, 0); continue; }
            }
            e::send(REP_EP, CHUNK as u64);
            continue;
        }
        if req == -11 {
            let tok = rd64(unsafe { pg.add(P_TOKEN) }) as usize;
            let chunk = rd64(unsafe { pg.add(P_CHUNK) }) as usize;
            if tok == 0 || tok > count { e::send(REP_EP, 0); continue; }
            let ent = ents[tok - 1];
            let off = chunk * CHUNK;
            let len = ent.size() as usize;
            if off >= len { e::send(REP_EP, 0); continue; }
            let n = core::cmp::min(CHUNK, len - off);
            let sector = ent.data_sector + (off / 512) as u64;
            let within = off % 512;
            if drv_read(sector, 0) != 0 { e::send(REP_EP, 0); continue; }
            if within == 0 {
                for k in 0..n { unsafe { *pg.add(P_DATA + k) = *pg.add(k); } }
            } else {
                for k in 0..n { unsafe { *pg.add(P_DATA + k) = *pg.add((within + k) % 512); } }
            }
            e::send(REP_EP, n as u64);
            continue;
        }
        if req == -2 {
            for i in 0..count {
                let d = unsafe { pg.add(i * DIR_ENTRY) };
                for k in 0..32 { unsafe { *d.add(k) = ents[i].name[k]; } }
                wr64(unsafe { d.add(32) }, ents[i].size());
            }
            e::send(REP_EP, count as u64);
            continue;
        }
        if req == -3 {
            let nm = b"easyfs";
            for (k, &b) in nm.iter().enumerate() { unsafe { *pg.add(k) = b; } }
            unsafe { *pg.add(nm.len()) = 0; }
            wr64(unsafe { pg.add(16) }, count as u64);
            e::send(REP_EP, 1);
            continue;
        }
        if req < 0 || (req as usize) >= count {
            e::send(REP_EP, 0);
            continue;
        }
        let ent = ents[req as usize];
        if drv_read(ent.data_sector, 0) != 0 { e::send(REP_EP, 0); continue; }
        for k in 0..32 { unsafe { *pg.add(NAME_OFF + k) = ent.name[k]; } }
        e::send(REP_EP, ent.size());
    }

    e::send(DRV_REQ, u64::MAX);
    e::log(DONE);
    e::exit(0);
}
