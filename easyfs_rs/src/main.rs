//! Disk-backed filesystem server, ring 3, safe Rust — `easyfs` (v2).
//!
//! Reads the "easyfs" on-disk layout from a virtio-blk disk (via the ring-3 blk
//! driver, ep60/ep61) and serves files over capability IPC. File data and the
//! directory listing live in a shared page (zero-copy); only small scalars cross
//! IPC.
//!
//! On-disk layout (see `tools/mkfs.py`):
//!   sector 0: superblock
//!     [0:8]   magic "EASYFS02"            (v1 was "EASYFS01": name[32]/sect@32/len@40)
//!     [8:16]  file count (u64 LE)
//!     [16:]   entries, 64 bytes each: name[48], data_sector(u64)@48, length(u64)@56
//!   file data sequentially from sector 1, ceil(len/512) sectors each.
//!   Names are PATHS ("/bin/hello"); the table is flat (directories are implicit).
//!
//! fs IPC protocol on ep50 (req) / ep51 (reply), SharedPage#0 = data page:
//!   req >= 0    legacy: cat file <req> (index) -> reply length; page[0..len], name@1024.
//!   req == -2   ls: reply = file count; page[i*40] = name[32]+length(u64)   (legacy)
//!   req == -3   mount: reply 1; page[0..]="easyfs", page[16..24]=count
//!   req == -1   stop
//!   req == -10  PATH_OPEN: path (NUL-terminated) at page[0..]; reply = (len<<16)|token
//!               token = 1-based table index (>0) or 0 on not-found.
//!   req == -11  READ_CHUNK: token at page[256], chunk index at page[264];
//!               reply = bytes in this chunk; data at page[2048..2048+n].
//!               Chunk size = 512B (one disk sector, blk-driver limit).
//!
//! Cap discovery by kind+order: SharedPage#0 = fs data page. Endpoints by id.

#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

const REQ_EP: u64 = 50; // fs request (RECV)
const REP_EP: u64 = 51; // fs reply  (SEND)
const DRV_REQ: u64 = 60; // blk driver request (SEND)
const DRV_REP: u64 = 61; // blk driver reply  (RECV)

const DIR_ENTRY: usize = 40; // legacy ls: name[32] + length(u64)
const NAME_OFF: usize = 1024; // legacy cat: name goes here
const MAX_FILES: usize = 64;

// v2 header/entry geometry
const NAME_FIELD: usize = 48;
const DSEC_OFF: usize = 48;
const LEN_OFF: usize = 56;
const ENTRY: usize = 64;
const TABLE_OFF: usize = 16;

// PATH_OPEN / READ_CHUNK page layout
const P_PATH: usize = 1024; // path (blk writes only [0..512] slot0; keep path clear)
const P_TOKEN: usize = 1280; // u64 token (disjoint from blk scratch/staging/ELF)
const P_CHUNK: usize = 1288; // u64 chunk index
const P_DATA: usize = 512; // chunk data lands here (blk uses [0..512])
const CHUNK: usize = 512;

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
    length: u64,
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
}

/// Ask the ring-3 blk driver to read `sector` into page slot `slot` (0..7).
fn drv_read(sector: u64, slot: u64) -> u64 {
    e::send(DRV_REQ, sector * 8 + slot);
    e::recv(DRV_REP)
}

/// Read the on-disk table entry `i` (may be on a later sector for i>=8). Reads
/// the relevant sector into slot 0 and copies the 64-byte entry out.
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

/// Find a table index whose name == `path`. Returns 1-based token or 0.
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

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);

    let page_slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) {
        Some(s) => s,
        None => { e::log(BAD); e::exit(1); }
    };
    let page = match e::map_shared(page_slot) {
        Some(p) => p,
        None => { e::log(BAD); e::exit(1); }
    };
    let pg = page as *mut u8;

    // Read + verify the superblock (sector 0).
    if drv_read(0, 0) != 0 {
        e::log(BAD);
        e::exit(1);
    }
    let magic = unsafe { core::slice::from_raw_parts(pg, 8) };
    // Accept v2 (path table) or legacy v1.
    let v2 = magic == b"EASYFS02";
    if !v2 && magic != b"EASYFS01" {
        e::log(BAD);
        e::exit(1);
    }
    let mut count = rd64(unsafe { pg.add(8) }) as usize;
    if count > MAX_FILES {
        count = MAX_FILES;
    }

    let mut ents = [Entry { data_sector: 0, length: 0, name: [0u8; NAME_FIELD] }; MAX_FILES];

    if v2 {
        // Parse the path table (may span sectors; re-read as needed).
        for i in 0..count {
            if !read_entry(pg, i, &mut ents) {
                e::log(0x7B00 | i as u64);
                e::exit(1);
            }
        }
    } else {
        // Legacy v1 geometry: name[32]@0, data_sector@32, length@40.
        if drv_read(0, 0) != 0 { e::log(BAD); e::exit(1); }
        for i in 0..count {
            let ep = unsafe { pg.add(16 + i * 64) };
            let mut name = [0u8; NAME_FIELD];
            for k in 0..32 {
                name[k] = unsafe { *ep.add(k) };
            }
            ents[i] = Entry {
                data_sector: rd64(unsafe { ep.add(32) }),
                length: rd64(unsafe { ep.add(40) }),
                name,
            };
        }
    }
    e::log(PARSED);
    e::log(0x7100 + count as u64);

    loop {
        let req = e::recv(REQ_EP) as i64;
        if req == -1 {
            break;
        }
        if req == -10 {
            // PATH_OPEN: path string at P_PATH.
            let mut plen = 0usize;
            while plen < 255 && unsafe { *pg.add(P_PATH + plen) } != 0 {
                plen += 1;
            }
            let path = unsafe { core::slice::from_raw_parts(pg.add(P_PATH), plen) };
            let tok = lookup(count, &ents, path);
            if tok == 0 {
                e::send(REP_EP, 0);
            } else {
                let len = ents[tok - 1].length;
                e::send(REP_EP, (len << 16) | (tok as u64 & 0xffff));
            }
            continue;
        }
        if req == -11 {
            // READ_CHUNK: token at P_TOKEN, chunk index at P_CHUNK.
            let tok = rd64(unsafe { pg.add(P_TOKEN) }) as usize;
            let chunk = rd64(unsafe { pg.add(P_CHUNK) }) as usize;
            if tok == 0 || tok > count {
                e::send(REP_EP, 0);
                continue;
            }
            let ent = ents[tok - 1];
            let off = chunk * CHUNK;
            if off >= ent.length as usize {
                e::send(REP_EP, 0);
                continue;
            }
            let n = core::cmp::min(CHUNK, ent.length as usize - off);
            let sector = ent.data_sector + (off / 512) as u64;
            let within = off % 512;
            if drv_read(sector, 0) != 0 {
                e::send(REP_EP, 0);
                continue;
            }
            // Copy [within..within+n] from slot 0 to P_DATA (n<=512, within<512).
            if within == 0 {
                for k in 0..n {
                    unsafe { *pg.add(P_DATA + k) = *pg.add(k); }
                }
            } else {
                // Chunk straddles a sector boundary only if CHUNK != 512; here CHUNK==512
                // and off is a multiple of 512 iff chunk*512, so within==0 always. Keep the
                // branch for safety if CHUNK/sector sizes diverge later.
                for k in 0..n {
                    unsafe { *pg.add(P_DATA + k) = *pg.add((within + k) % 512); }
                }
            }
            e::send(REP_EP, n as u64);
            continue;
        }
        if req == -2 {
            // ls (legacy): flat listing.
            for i in 0..count {
                let d = unsafe { pg.add(i * DIR_ENTRY) };
                for k in 0..32 {
                    unsafe { *d.add(k) = ents[i].name[k]; }
                }
                wr64(unsafe { d.add(32) }, ents[i].length);
            }
            e::send(REP_EP, count as u64);
            continue;
        }
        if req == -3 {
            // mount
            let nm = b"easyfs";
            for (k, &b) in nm.iter().enumerate() {
                unsafe { *pg.add(k) = b; }
            }
            unsafe { *pg.add(nm.len()) = 0; }
            wr64(unsafe { pg.add(16) }, count as u64);
            e::send(REP_EP, 1);
            continue;
        }
        if req < 0 || (req as usize) >= count {
            e::send(REP_EP, 0);
            continue;
        }
        // legacy cat file <req> (index)
        let ent = ents[req as usize];
        let r = drv_read(ent.data_sector, 0);
        if r != 0 {
            e::send(REP_EP, 0);
            continue;
        }
        for k in 0..32 {
            unsafe { *pg.add(NAME_OFF + k) = ent.name[k]; }
        }
        e::send(REP_EP, ent.length);
    }

    e::send(DRV_REQ, u64::MAX); // stop the blk driver (-1)
    e::log(DONE);
    e::exit(0);
}
