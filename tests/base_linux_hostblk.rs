//! hostblk_rs — base-linux HOST-FILE block driver. Speaks the EXACT virtio_blk
//! sector protocol (blk-req / blk-rep endpoints + the "blk-data" shared page) but
//! is backed by a HOST FILE (a minix image) instead of a virtio device. So the
//! REAL, unmodified minixfs_rs runs on top of it natively on Linux — no VM, no
//! virtio, no MMIO.
//!
//! Request words are decoded identically to virtio_blk:
//!   bulk read  : 0xBB << 56 | nsec(16) | slot(4)<<16 | start_sector(32)<<24
//!   bulk write : 0xAA << 56 | ...
//!   single     : sector*8+slot (read) | -(sector*8+slot)-2 (write)
//! Reads fill the shared data page at slot*512; writes source from it. The page is
//! the same memfd minixfs mapped as "blk-data" (zero-copy), so a pread/pwrite into
//! that page is all that is needed.

#![no_std]
#![no_main]

use easyrt as e;
use easyrt::linux;

// The host minix-image path is generated at build time (the test writes this file
// with the absolute path of the image it just created).
include!("hostblk_image.rs"); // const HOSTBLK_IMAGE: &[u8]   (no NUL)

const UP: u64 = 0xD101;    // HOSTBLK_UP
const READY: u64 = 0xD102; // HOSTBLK_READY
const BAD: u64 = 0xD1BAD;

#[inline] fn req_ep() -> u64 { e::endpoint_named(manifest::endpoint::BLK_REQ).unwrap_or(u64::MAX) }
#[inline] fn rep_ep() -> u64 { e::endpoint_named(manifest::endpoint::BLK_REP).unwrap_or(u64::MAX) }
#[inline] fn req_ep2() -> u64 { e::endpoint_named(manifest::endpoint::FS_BLK_REQ).unwrap_or(u64::MAX) }
#[inline] fn rep_ep2() -> u64 { e::endpoint_named(manifest::endpoint::FS_BLK_REP).unwrap_or(u64::MAX) }

const SECTOR: u64 = 512;

fn main() -> ! {
    e::log(UP);
    // The image path is baked at build time by the test (see HOSTBLK_IMAGE).
    let path = HOSTBLK_IMAGE;
    let mut pbuf = [0u8; 256];
    let n = path.len().min(255);
    pbuf[..n].copy_from_slice(&path[..n]);
    pbuf[n] = 0;
    let fd = match linux::host_open(&pbuf[..n + 1], true) {
        Some(f) => f,
        None => { e::log(BAD | (1 << 16)); e::exit(1) }
    };
    let _ = linux::host_size(fd);

    // Endpoints: minixfs asks for blk-req/blk-rep (FS_BLK_*); bootinit names the
    // block driver blk-req/blk-rep (BLK_REQ/REP). Accept either.
    let reqs = { let a = req_ep(); if a != u64::MAX { a } else { req_ep2() } };
    let reps = { let a = rep_ep(); if a != u64::MAX { a } else { rep_ep2() } };
    if reqs == u64::MAX || reps == u64::MAX { e::log(BAD | (2 << 16)); e::exit(1) }

    // The shared data page (minixfs mapped the SAME memfd as "blk-data").
    let dslot = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"blk-data") {
        Some(s) => s, None => { e::log(BAD | (3 << 16)); e::exit(1) }
    };
    let dva = match e::map_shared(dslot) {
        Some(v) => v, None => { e::log(BAD | (3 << 16)); e::exit(1) }
    };
    e::log(READY);

    loop {
        let w = e::recv(reqs);
        if w == u64::MAX { break; }
        // Bulk read
        if (w & 0xFF00_0000_0000_0000) == 0xBB00_0000_0000_0000 {
            let nsec = (w & 0xFFFF) as u64;
            let slot = ((w >> 16) & 0xF) as u64;
            let start = (w >> 24) & 0xFFFF_FFFF;
            if nsec == 0 || slot + nsec > 8 { e::send(reps, u64::MAX); continue; }
            let off = (slot * SECTOR) as usize;
            let len = (nsec * SECTOR) as usize;
            let page = e::slice_at_mut(dva + off, len);
            let got = linux::host_pread(fd, page, start * SECTOR) as u64 / SECTOR;
            e::send(reps, (got << 32) | (if got == nsec { 0 } else { 1 }));
            continue;
        }
        // Bulk write
        if (w & 0xFF00_0000_0000_0000) == 0xAA00_0000_0000_0000 {
            let nsec = (w & 0xFFFF) as u64;
            let slot = ((w >> 16) & 0xF) as u64;
            let start = (w >> 24) & 0xFFFF_FFFF;
            if nsec == 0 || slot + nsec > 8 { e::send(reps, u64::MAX); continue; }
            let off = (slot * SECTOR) as usize;
            let len = (nsec * SECTOR) as usize;
            let page = e::slice_at(dva + off, len);
            let put = linux::host_pwrite(fd, page, start * SECTOR) as u64 / SECTOR;
            e::send(reps, (put << 32) | (if put == nsec { 0 } else { 1 }));
            continue;
        }
        // Single sector read/write
        let (write, code) = if (w as i64) < 0 { (true, (-(w as i64) - 2) as u64) } else { (false, w) };
        let sector = code / 8;
        let slot = (code % 8) as usize;
        let off = slot * 512;
        let rc = if write {
            let page = e::slice_at(dva + off, 512);
            if linux::host_pwrite(fd, page, sector * SECTOR) == 512 { 0 } else { 1 }
        } else {
            let page = e::slice_at_mut(dva + off, 512);
            if linux::host_pread(fd, page, sector * SECTOR) == 512 { 0 } else { 1 }
        };
        e::send(reps, rc as u64);
    }
    e::exit(0);
}

e::easy_entry!(main);
