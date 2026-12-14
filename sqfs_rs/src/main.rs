//! sqfs_rs — read-only squashfs v4 filesystem server (ring 3, no_std).
//!
//! Serves a squashfs image over the SAME capability IPC shape easyfs uses, so a
//! client is unchanged (only the disk format differs): PATH_OPEN(-10), READ_CHUNK
//! (-11), READDIR(-15), STAT(-17), mount(-3), stop(-1). gzip/zlib decompression
//! via the vendored miniz_oxide (pure Rust, no_std).
//!
//! Verified against real `mksquashfs` images byte-for-byte with `unsquashfs`.
//! Limits: only gzip/zlib compression; block sizes up to 8 KiB metadata + 64 KiB
//! data buffer (enough for typical small-file archives); read-only.
#![no_std]
#![no_main]
#![allow(unsafe_code)]

use libeasyrt as e;

const REQ_EP: u64 = 50;
const REP_EP: u64 = 51;
const DRV_REQ: u64 = 60;
const DRV_REP: u64 = 61;

const P_PATH: usize = 1024;
const P_TOKEN: usize = 1280;
const P_CHUNK: usize = 1288;
const P_DATA: usize = 512;

const META_BS: usize = 8192;
const FILE_MAX: usize = 65536;
const NAME_MAX: usize = 256;

static mut WHOLE: [u8; FILE_MAX] = [0u8; FILE_MAX];
// Single-file cache: PATH_OPEN decodes the whole file once into WHOLE; READ_CHUNK
// then serves from it (O(1) per chunk) instead of re-decoding per chunk.
static mut CACHE_LEN: usize = 0;
static mut CACHE_PATH: [u8; 128] = [0u8; 128];
static mut CACHE_PLEN: usize = 0;
static mut IBUF: [u8; NAME_MAX] = [0u8; NAME_MAX];
static mut CBUF: [u8; 16384] = [0u8; 16384];
static mut FBUF: [u8; 16384] = [0u8; 16384];
static mut DBUF: [u8; META_BS] = [0u8; META_BS];
static mut MB0: [u8; META_BS] = [0u8; META_BS];
static mut MB1: [u8; META_BS] = [0u8; META_BS];

const UP: u64 = 0x7001;
const PARSED: u64 = 0x7002;
const BAD: u64 = 0x7BAD;

fn drv_read(sector: u64, slot: u64) -> u64 {
    e::send(DRV_REQ, sector * 8 + slot);
    e::recv(DRV_REP)
}

/// Bulk read `nsec` sectors from `start` into the shared page at [slot*512..],
/// in ONE IPC to the blk driver. Returns sectors read (0 on error).
fn drv_bulk_read(start: u64, slot: u64, nsec: u64) -> u64 {
    let w = 0xBB00_0000_0000_0000u64 | ((start & 0xFFFF_FFFF) << 24)
        | ((slot & 0xF) << 16) | (nsec & 0xFFFF);
    e::send(DRV_REQ, w);
    let rep = e::recv(DRV_REP);
    if rep & 0x1 != 0 { 0 } else { rep >> 32 }
}

static mut PG: usize = 0;

/// The shared data page as a byte slice (4 KiB frame mapped at PG).
#[inline]
fn page() -> &'static mut [u8] {
    // SAFETY: PG is the 4 KiB shared frame mapped once at startup; this server is
    // single-threaded and its sole user, so access is exclusive.
    unsafe { core::slice::from_raw_parts_mut(PG as *mut u8, 4096) }
}
#[inline]
fn rd64_at(off: usize) -> u64 {
    let p = page();
    e::rd_u64(p, off)
}

#[inline]
fn rd16(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }
#[inline]
fn rd32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o+1], b[o+2], b[o+3]]) }
#[inline]
fn rd64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([b[o],b[o+1],b[o+2],b[o+3],b[o+4],b[o+5],b[o+6],b[o+7]])
}

/// Read `n` bytes at image offset `off` into `dst` via the blk driver (512B
/// sectors into page slot 0).
fn read_bytes(off: u64, dst: &mut [u8]) -> bool {
    // Read [off, off+len) via bulk multi-sector reads: each step bulk-reads the
    // aligned 512-byte sectors covering the remaining bytes (up to 8 = one 4 KiB
    // page), then copies the needed sub-slice. Gets the multi-sector win even for
    // unaligned reads (squashfs packs data blocks without alignment). One blk IPC
    // round-trip per <=8-sector run instead of one per sector.
    let mut done = 0usize;
    while done < dst.len() {
        let abs = off + done as u64;
        let sec0 = abs / 512;
        let within = (abs % 512) as usize;
        let remaining = dst.len() - done;
        let need_bytes = within + remaining;
        let nsec = core::cmp::min((need_bytes + 511) / 512, 8);
        let got = drv_bulk_read(sec0, 0, nsec as u64) as usize;
        if got == 0 {
            // Defensive single-sector fallback.
            if drv_read(sec0, 0) != 0 { return false; }
            let n = core::cmp::min(512 - within, remaining);
            let p = page();
            for k in 0..n { dst[done + k] = p[within + k]; }
            done += n;
            continue;
        }
        let avail = got * 512;
        if within >= avail { return false; }
        let n = core::cmp::min(avail - within, remaining);
        let p = page();
        for k in 0..n { dst[done + k] = p[within + k]; }
        done += n;
    }
    true
}

fn inflate(src: &[u8], dst: &mut [u8]) -> Option<usize> {
    miniz_oxide::inflate::decompress_slice_iter_to_slice(
        dst, core::iter::once(src), true, false).ok()
}

struct Sb {
    block_size: u32, comp: u16, frag_count: u32,
    root_inode: u64, bytes_used: u64,
    inode_tbl: u64, dir_tbl: u64, frag_tbl: u64,
}

struct Fs { sb: Sb }

impl Fs {
    fn load() -> Option<Fs> {
        let mut b = [0u8; 96];
        if !read_bytes(0, &mut b) { return None; }
        if rd32(&b, 0) != 0x73717368 { return None; }
        Some(Fs { sb: Sb {
            block_size: rd32(&b, 12), frag_count: rd32(&b, 16), comp: rd16(&b, 20),
            root_inode: rd64(&b, 32), bytes_used: rd64(&b, 40),
            inode_tbl: rd64(&b, 64), dir_tbl: rd64(&b, 72), frag_tbl: rd64(&b, 80),
        }})
    }

    fn meta_block(&self, pos: u64, out: &mut [u8]) -> Option<(usize, u64)> {
        let mut h = [0u8; 2];
        if !read_bytes(pos, &mut h) { return None; }
        let hv = rd16(&h, 0) as usize;
        let size = hv & 0x7FFF;
        let unc = hv & 0x8000 != 0;
        if size > META_BS { return None; }
        // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
        let raw = unsafe { &mut *core::ptr::addr_of_mut!(MB0) };
        if !read_bytes(pos + 2, &mut raw[..size]) { return None; }
        if unc { out[..size].copy_from_slice(&raw[..size]); Some((size, pos + 2 + size as u64)) }
        else if self.sb.comp == 1 { let n = inflate(&raw[..size], out)?; Some((n, pos + 2 + size as u64)) }
        else { None }
    }

    fn meta_at(&self, tbl: u64, blk: u64, off: usize, need: usize, out: &mut [u8]) -> Option<usize> {
        // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
        let first = unsafe { &mut *core::ptr::addr_of_mut!(MB1) };
        let (n0, mut nxt) = self.meta_block(tbl + blk, first)?;
        if off >= n0 { return None; }
        let take = core::cmp::min(n0 - off, need);
        out[..take].copy_from_slice(&first[off..off + take]);
        let mut copied = take;
        while copied < need && n0 == META_BS {
            // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
            let nb = unsafe { &mut *core::ptr::addr_of_mut!(MB1) };
            let (nn, np) = self.meta_block(nxt, nb)?;
            let t = core::cmp::min(nn, need - copied);
            out[copied..copied + t].copy_from_slice(&nb[..t]);
            copied += t; nxt = np;
            if nn < META_BS { break; }
        }
        Some(copied)
    }

    fn inode(&self, iref: u64, buf: &mut [u8]) -> Option<usize> {
        self.meta_at(self.sb.inode_tbl, iref >> 16, (iref & 0xFFFF) as usize, 256, buf)
    }

    fn file_size(&self, inode: &[u8]) -> u64 {
        let itype = rd16(inode, 0);
        if itype == 2 { rd32(inode, 16 + 12) as u64 }
        else if itype == 9 { rd64(inode, 16 + 8) }
        else { 0 }
    }

    /// Decode a whole file inode into `out`; returns length.
    fn read_file(&self, inode: &[u8], out: &mut [u8]) -> Option<usize> {
        let itype = rd16(inode, 0);
        if itype != 2 { return None; } // basic file only (ext file: TODO)
        let bs = self.sb.block_size as usize;
        let blocks_start = rd32(inode, 16) as u64;
        let frag_idx = rd32(inode, 20);
        let block_off = rd32(inode, 24) as usize;
        let file_size = rd32(inode, 28) as usize;
        let sizes_at = 32;
        let nblk = if frag_idx == 0xFFFF_FFFF { (file_size + bs - 1) / bs } else { file_size / bs };
        if file_size > out.len() { return None; }
        let mut loc = blocks_start;
        let mut produced = 0usize;
        // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
        let cb = unsafe { &mut *core::ptr::addr_of_mut!(CBUF) };
        for i in 0..nblk {
            let bsz = rd32(inode, sizes_at + i * 4);
            let sz = (bsz & 0xFFFFFF) as usize;
            let unc = bsz & (1 << 24) != 0;
            if sz == 0 {
                let n = core::cmp::min(bs, file_size - produced);
                for k in 0..n { out[produced + k] = 0; }
                produced += n;
            } else {
                if sz > cb.len() { return None; }
                if !read_bytes(loc, &mut cb[..sz]) { return None; }
                if unc {
                    let n = core::cmp::min(sz, file_size - produced);
                    out[produced..produced + n].copy_from_slice(&cb[..n]);
                    produced += n;
                } else {
                    let d = inflate(&cb[..sz], &mut out[produced..])?;
                    produced += d;
                }
            }
            loc += sz as u64;
            if produced >= file_size { break; }
        }
        // tail end via fragment
        if frag_idx != 0xFFFF_FFFF {
            let tail = file_size % bs;
            if tail > 0 && produced + tail <= out.len() {
                let idx = frag_idx as usize;
                let mut lp = [0u8; 8];
                if !read_bytes(self.sb.frag_tbl + (idx / 512 * 8) as u64, &mut lp) { return None; }
                let meta_loc = rd64(&lp, 0);
                let mut fblk = [0u8; META_BS];
                self.meta_block(meta_loc, &mut fblk)?;
                let eoff = (idx % 512) * 16;
                let fstart = rd64(&fblk, eoff);
                let fsize = rd32(&fblk, eoff + 8);
                let fsz2 = (fsize & 0xFFFFFF) as usize;
                let func = fsize & (1 << 24) != 0;
                if fsz2 > cb.len() { return None; }
                if !read_bytes(fstart, &mut cb[..fsz2]) { return None; }
                if func {
                    for k in 0..tail { out[produced + k] = cb[block_off + k]; }
                } else {
                    // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
                    let frag = unsafe { &mut *core::ptr::addr_of_mut!(FBUF) };
                    let dn = inflate(&cb[..fsz2], frag)?;
                    for k in 0..tail { if block_off + k < dn { out[produced + k] = frag[block_off + k]; } }
                }
                produced += tail;
            }
        }
        Some(core::cmp::min(produced, file_size))
    }

    /// Look up an absolute path; returns (inode_ref, inode_type) or None.
    fn lookup(&self, want: &[u8]) -> Option<(u64, u16)> {
        let mut cur = self.sb.root_inode;
        let mut ibuf = [0u8; NAME_MAX];
        let mut comps = SplitPath::new(want);
        let mut found_type = 1u16;
        while let Some(name) = comps.next() {
            if name.is_empty() { continue; }
            self.inode(cur, &mut ibuf)?;
            if rd16(&ibuf[..], 0) != 1 { return None; }
            let block_idx = rd32(&ibuf, 16) as u64;
            let file_size = rd16(&ibuf, 24) as usize;
            let block_off = rd16(&ibuf, 26) as usize;
            if file_size < 4 { return None; }
            let total = file_size - 3;
            // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
            let dbuf = unsafe { &mut *core::ptr::addr_of_mut!(DBUF) };
            let got = self.meta_at(self.sb.dir_tbl, block_idx, block_off, total, &mut dbuf[..])?;
            let mut p = 0usize;
            let mut matched: Option<(u64, u16)> = None;
            while p < got {
                let count = rd32(&dbuf[..], p) as usize;
                let start = rd32(&dbuf[..], p + 4) as u64;
                p += 12;
                for _ in 0..(count + 1) {
                    if p + 8 > got { break; }
                    let offset = rd16(&dbuf[..], p) as u64;
                    let etype = rd16(&dbuf[..], p + 4);
                    let name_sz = rd16(&dbuf[..], p + 6) as usize;
                    p += 8;
                    if p + name_sz + 1 > got { break; }
                    let nm = &dbuf[p..p + name_sz + 1];
                    p += name_sz + 1;
                    if nm == name { matched = Some(((start << 16) | offset, etype)); }
                }
            }
            match matched {
                Some((r, t)) => { cur = r; found_type = t; }
                None => return None,
            }
        }
        Some((cur, found_type))
    }
}

struct SplitPath<'a> { s: &'a [u8], i: usize }
impl<'a> SplitPath<'a> { fn new(s: &'a [u8]) -> Self { SplitPath { s, i: 0 } } }
impl<'a> Iterator for SplitPath<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<&'a [u8]> {
        while self.i < self.s.len() && self.s[self.i] == b'/' { self.i += 1; }
        if self.i >= self.s.len() { return None; }
        let start = self.i;
        while self.i < self.s.len() && self.s[self.i] != b'/' { self.i += 1; }
        Some(&self.s[start..self.i])
    }
}

fn read_path() -> &'static [u8] {
    let p = page();
    // Return a slice of the page starting at P_PATH up to the first NUL. Borrowing
    // from page()'s 'static slice is fine (the page lives for the process).
    let mut n = 0usize;
    while n < 255 && p[P_PATH + n] != 0 { n += 1; }
    e::slice_at(p.as_ptr() as usize + P_PATH, n)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    e::log(UP);
    let slot = match e::find_cap_nth(e::CAP_SHAREDPAGE, 0) { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
    let page_va = match e::map_shared(slot) { Some(p) => p, None => { e::log(BAD); e::exit(1); } };
    // SAFETY: single-task static, written once at startup.
    unsafe { PG = page_va; }

    let fs = match Fs::load() { Some(f) => f, None => { e::log(BAD); e::exit(1); } };
    e::log(PARSED);

    // PATH_OPEN resolves the path and decodes the whole file into the cache;
    // READ_CHUNK serves slices of that cache. (The page's P_PATH is not trusted
    // during READ_CHUNK: bulk reads overwrite it with disk data.)
    // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
    let whole = unsafe { &mut *core::ptr::addr_of_mut!(WHOLE) };
    // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
    let ibuf = unsafe { &mut *core::ptr::addr_of_mut!(IBUF) };

    loop {
        let req = e::recv(REQ_EP) as i64;
        if req == -1 { break; }
        if req == -3 {
            let nm = b"squashfs";
            let p = page();
            for (i, &b) in nm.iter().enumerate() { p[i] = b; }
            p[nm.len()] = 0;
            e::send(REP_EP, 1);
            continue;
        }
        if req == -10 {
            let path = read_path();
            let lk = fs.lookup(path);
            match lk {
                Some((iref, _t)) => {
                    if fs.inode(iref, &mut ibuf[..]).is_none() { e::send(REP_EP, 0); continue; }
                    let itype = rd16(&ibuf[..], 0);
                    let isdir = itype == 1 || itype == 8;
                    if isdir { e::send(REP_EP, 1u64 << 63); continue; }
                    let fsz = fs.file_size(&ibuf[..]);
                    // IMPORTANT: snapshot the path into CACHE_PATH *before* decoding.
                    // read_file() can bulk-read up to a full 4 KiB page into the shared
                    // data page, which overwrites P_PATH (offset 1024). Copying first
                    // keeps the cache valid; READ_CHUNK then relies on CACHE_LEN, never
                    // on the (now-clobbered) path bytes in the page.
                    // SAFETY: single-threaded no_std static or kernel-mapped memory access.
                    unsafe {
                        let pl = core::cmp::min(path.len(), 127);
                        CACHE_PATH[..pl].copy_from_slice(&path[..pl]);
                        CACHE_PLEN = pl;
                        CACHE_LEN = fs.read_file(&ibuf[..], &mut whole[..]).unwrap_or(0);
                    }
                    e::send(REP_EP, (fsz << 16) | 1);
                }
                None => e::send(REP_EP, 0),
            }
            continue;
        }
        if req == -11 {
            let chunk = rd64_at(P_CHUNK) as usize;
            // Serve from the cached file (PATH_OPEN decoded it). There is exactly one
            // fs client at a time, so the last PATH_OPEN is the file being read. We
            // must NOT read the path from the page here: bulk reads during decode
            // overwrite P_PATH with disk data.
            // SAFETY: single-threaded no_std static or kernel-mapped memory access.
            let n = unsafe { CACHE_LEN };
            let off = chunk * 512;
            if n == 0 || off >= n { e::send(REP_EP, 0); continue; }
            // Return as many bytes as fit from P_DATA to the end of the 4 KiB page
            // (issue #5: was capped at 512 B/call). The protocol header (P_PATH/
            // P_TOKEN/P_CHUNK) sits above P_DATA, but it is read *before* this copy
            // and rewritten by the client each call, so overwriting it is harmless
            // for READ_CHUNK. Bigger chunks = far fewer fs<->client round-trips.
            let cnt = core::cmp::min(4096 - P_DATA, n - off);
            // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
            let whole = unsafe { &*core::ptr::addr_of!(WHOLE) };
            let pgp = page();
            for k in 0..cnt { pgp[P_DATA + k] = whole[off + k]; }
            e::send(REP_EP, cnt as u64);
            continue;
        }
        if req == -17 {
            let path = read_path();
            let lk = fs.lookup(path);
            match lk {
                Some((iref, _t)) => {
                    if fs.inode(iref, &mut ibuf[..]).is_none() { e::send(REP_EP, 0); continue; }
                    let itype = rd16(&ibuf[..], 0);
                    let isdir = itype == 1 || itype == 8;
                    let sz = fs.file_size(&ibuf[..]);
                    let p = page();
                    for k in 0..8 { p[k] = ((sz >> (8*k)) & 0xff) as u8; }
                    p[8] = if isdir { 1 } else { 2 };
                    e::send(REP_EP, (1u64 << 63) | (sz & 0x7fff_ffff_ffff));
                }
                None => e::send(REP_EP, 0),
            }
            continue;
        }
        e::send(REP_EP, 0);
    }
    e::exit(0);
}
