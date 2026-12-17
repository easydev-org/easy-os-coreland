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

use easyrt as e;

// Endpoints by cap order (no numeric ids). bootinit grants sqfs, in order:
//   EP#0=fs_req, EP#1=fs_rep, EP#2=blk_req, EP#3=blk_rep.
use core::sync::atomic::AtomicU64;
static REQ_EP: AtomicU64 = AtomicU64::new(0);
static REP_EP: AtomicU64 = AtomicU64::new(0);
static DRV_REQ_EP: AtomicU64 = AtomicU64::new(0);
static DRV_REP_EP: AtomicU64 = AtomicU64::new(0);
#[inline] fn req_ep() -> u64 { REQ_EP.load(core::sync::atomic::Ordering::Relaxed) }
#[inline] fn rep_ep() -> u64 { REP_EP.load(core::sync::atomic::Ordering::Relaxed) }
#[inline] fn drv_req() -> u64 { DRV_REQ_EP.load(core::sync::atomic::Ordering::Relaxed) }
#[inline] fn drv_rep() -> u64 { DRV_REP_EP.load(core::sync::atomic::Ordering::Relaxed) }

const P_TOKEN: usize = 1280;
const P_CHUNK: usize = 1288;

const META_BS: usize = 8192;
const FILE_MAX: usize = 65536;
const NAME_MAX: usize = 256;
const INODE_MAX: usize = 8192; // big enough for 32 + 4*nblk block-size tables (see inode())

static mut WHOLE: [u8; FILE_MAX] = [0u8; FILE_MAX];
// Single-file cache: PATH_OPEN decodes the whole file once into WHOLE; READ_CHUNK
// then serves from it (O(1) per chunk) instead of re-decoding per chunk.
static mut CACHE_LEN: usize = 0;
static mut CACHE_PATH: [u8; 128] = [0u8; 128];
static mut CACHE_PLEN: usize = 0;
// Streaming read state (issue #8): the open file's inode + size, decoded per
// block on demand in READ_CHUNK instead of buffering the whole file.
static mut CUR_INODE: [u8; INODE_MAX] = [0u8; INODE_MAX];
static mut CUR_LEN: usize = 0;
static mut IBUF: [u8; INODE_MAX] = [0u8; INODE_MAX];
// A squashfs data block can be up to the filesystem block size (128 KiB by
// default). These scratch buffers must hold one whole block: compressed input in
// CBUF, inflated output in FBUF. 16 KiB was less than one block, so any file with
// a full data block (>= block_size) failed the `sz > cb.len()` check → None.
const MAX_BLOCK: usize = 128 * 1024;
static mut CBUF: [u8; MAX_BLOCK] = [0u8; MAX_BLOCK];
static mut FBUF: [u8; MAX_BLOCK] = [0u8; MAX_BLOCK];
static mut DBUF: [u8; META_BS] = [0u8; META_BS];
static mut MB0: [u8; META_BS] = [0u8; META_BS];
static mut MB1: [u8; META_BS] = [0u8; META_BS];

const UP: u64 = 0x7001;
const PARSED: u64 = 0x7002;
const BAD: u64 = 0x7BAD;

fn drv_read(sector: u64, slot: u64) -> u64 {
    e::send(drv_req(), sector * 8 + slot);
    e::recv(drv_rep())
}

/// Bulk read `nsec` sectors from `start` into the shared page at [slot*512..],
/// in ONE IPC to the blk driver. Returns sectors read (0 on error).
fn drv_bulk_read(start: u64, slot: u64, nsec: u64) -> u64 {
    let w = 0xBB00_0000_0000_0000u64 | ((start & 0xFFFF_FFFF) << 24)
        | ((slot & 0xF) << 16) | (nsec & 0xFFFF);
    e::send(drv_req(), w);
    let rep = e::recv(drv_rep());
    if rep & 0x1 != 0 { 0 } else { rep >> 32 }
}

static mut PG: usize = 0;
static mut PG_LEN: usize = 0;
/// DMA region size (must match bootinit's blk-data region: 64 frames = 256 KiB).
const DMA_REGION_BYTES: usize = 256 * 1024;

/// The shared data page as a byte slice (4 KiB frame mapped at PG).
#[inline]
fn page() -> &'static mut [u8] {
    // SAFETY: PG is the whole blk-data DMA region (256 KiB) mapped once at startup;
    // this server is single-threaded and its sole user, so access is exclusive.
    unsafe { core::slice::from_raw_parts_mut(PG as *mut u8, PG_LEN) }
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
        // One DMA reads as many sectors as the region can hold (region_bytes/512),
        // covering the whole block remainder in a single request.
        let max_nsec = (unsafe { PG_LEN } / 512).max(1);
        let nsec = core::cmp::min((need_bytes + 511) / 512, max_nsec);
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
        let mut mb0 = [0u8; META_BS];
        let raw = &mut mb0[..];
        if !read_bytes(pos + 2, &mut raw[..size]) { return None; }
        if unc { out[..size].copy_from_slice(&raw[..size]); Some((size, pos + 2 + size as u64)) }
        else if self.sb.comp == 1 { let n = inflate(&raw[..size], out)?; Some((n, pos + 2 + size as u64)) }
        else { None }
    }

    fn meta_at(&self, tbl: u64, blk: u64, off: usize, need: usize, out: &mut [u8]) -> Option<usize> {
        let mut mb1a = [0u8; META_BS];
        let first = &mut mb1a[..];
        let (n0, mut nxt) = self.meta_block(tbl + blk, first)?;
        if off >= n0 { return None; }
        let take = core::cmp::min(n0 - off, need);
        out[..take].copy_from_slice(&first[off..off + take]);
        let mut copied = take;
        while copied < need && n0 == META_BS {
            let mut mb1b = [0u8; META_BS];
            let nb = &mut mb1b[..];
            let (nn, np) = self.meta_block(nxt, nb)?;
            let t = core::cmp::min(nn, need - copied);
            out[copied..copied + t].copy_from_slice(&nb[..t]);
            copied += t; nxt = np;
            if nn < META_BS { break; }
        }
        Some(copied)
    }

    fn inode(&self, iref: u64, buf: &mut [u8]) -> Option<usize> {
        // Read the basic-file inode header (32 bytes) first, then the whole
        // block-size table (4 bytes per block). A large file's table (32+4*nblk)
        // far exceeds 256 bytes, so we must read the whole thing — otherwise the
        // sizes for later blocks are garbage and inflate() panics (issue #8).
        let blk = iref >> 16;
        let off = (iref & 0xFFFF) as usize;
        let mut hdr = [0u8; 32];
        if self.meta_at(self.sb.inode_tbl, blk, off, 32, &mut hdr)? < 32 { return None; }
        let itype = rd16(&hdr, 0);
        if itype != 2 && itype != 9 { // non file (dir/symlink/etc): return the 32-byte head
            if buf.len() < 32 { return None; }
            buf[..32].copy_from_slice(&hdr);
            return Some(32);
        }
        let bs = self.sb.block_size as usize;
        let (hdr_len, file_size, frag_idx) = if itype == 2 {
            (32usize, rd32(&hdr, 28) as usize, rd32(&hdr, 20))
        } else {
            // extended header is 56 bytes; need more than the 32-byte probe.
            let mut eh = [0u8; 56];
            if self.meta_at(self.sb.inode_tbl, blk, off, 56, &mut eh)? < 56 { return None; }
            (56usize, rd64(&eh, 16) as usize, rd32(&eh, 40))
        };
        let nblk = if frag_idx == 0xFFFF_FFFF { (file_size + bs - 1) / bs } else { file_size / bs };
        let need = core::cmp::min(hdr_len + nblk * 4, buf.len());
        if buf.len() < hdr_len { return None; }
        let got = self.meta_at(self.sb.inode_tbl, blk, off, need, buf)?;
        Some(got)
    }

    fn file_size(&self, inode: &[u8]) -> u64 {
        let itype = rd16(inode, 0);
        if itype == 2 { rd32(inode, 16 + 12) as u64 }      // basic: file_size @28 (u32)
        else if itype == 9 { rd64(inode, 16) }             // extended: file_size @16 (u64) (#14)
        else { 0 }
    }

    /// File inode field layout (basic type 2 vs extended type 9).
    /// basic:    blocks_start @16 (u32), file_size @28 (u32), size table @32
    /// extended: blocks_start @8  (u64), file_size @16 (u64), size table @56
    fn file_layout(inode: &[u8]) -> Option<(u64, usize, usize)> {
        match rd16(inode, 0) {
            2 => Some((rd32(inode, 16) as u64, rd32(inode, 28) as usize, 32)),
            9 => Some((rd64(inode, 8), rd64(inode, 16) as usize, 56)),
            _ => None,
        }
    }

    /// Streaming decode of [off, off+dst.len()) of a file: decodes ONLY the
    /// squashfs blocks covering the range (no whole-file buffer — issue #8).
    /// Returns bytes produced (clamped to file size).
    fn read_range(&self, inode: &[u8], off: usize, dst: &mut [u8]) -> Option<usize> {
        if rd16(inode, 0) != 2 && rd16(inode, 0) != 9 { return None; } // type 2/9
        let bs = self.sb.block_size as usize;
        let ext = rd16(inode, 0) == 9;
        let (blocks_start, file_size, sizes_at) = Fs::file_layout(inode)?;
        let frag_idx = if ext { rd32(inode, 40) } else { rd32(inode, 20) };
        let block_off = rd32(inode, 24) as usize;
        let nblk = if frag_idx == 0xFFFF_FFFF { (file_size + bs - 1) / bs } else { file_size / bs };
        if off >= file_size || dst.is_empty() { return Some(0); }
        let want = core::cmp::min(dst.len(), file_size - off);

        let first_blk = off / bs;
        let mut loc = blocks_start;
        for i in 0..first_blk {
            let bsz = rd32(inode, sizes_at + i * 4);
            loc += (bsz & 0xFFFFFF) as u64;
        }

        let mut produced = 0usize;
        let mut blk_pos = first_blk * bs;
        let mut i = first_blk;
        while produced < want && i < nblk {
            let bsz = rd32(inode, sizes_at + i * 4);
            let sz = (bsz & 0xFFFFFF) as usize;
            let unc = bsz & (1 << 24) != 0;
            let blk_len = core::cmp::min(bs, file_size - blk_pos);
            // SAFETY: single-task static scratch CBUF; exclusive use this call.
            let cb = unsafe { &mut *core::ptr::addr_of_mut!(CBUF) };
            if cb.len() < bs { return None; }
            let have;
            if sz == 0 {
                for k in 0..blk_len { cb[k] = 0; }
                have = blk_len;
            } else {
                if sz > cb.len() { return None; }
                if !read_bytes(loc, &mut cb[..sz]) { return None; }
                if unc {
                    have = core::cmp::min(sz, blk_len);
                } else {
                    // SAFETY: single-task static FBUF as inflate output, distinct from cb.
                    let fb = unsafe { &mut *core::ptr::addr_of_mut!(FBUF) };
                    let dn = inflate(&cb[..sz], fb)?;
                    let n = core::cmp::min(dn, blk_len);
                    // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
                    let fb2 = unsafe { &*core::ptr::addr_of!(FBUF) };
                    cb[..n].copy_from_slice(&fb2[..n]);
                    have = n;
                }
            }
            let cur_off = off + produced;
            if cur_off >= blk_pos && cur_off < blk_pos + have {
                let src_start = cur_off - blk_pos;
                let n = core::cmp::min(have - src_start, want - produced);
                // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
                let cb2 = unsafe { &*core::ptr::addr_of!(CBUF) };
                dst[produced..produced + n].copy_from_slice(&cb2[src_start..src_start + n]);
                produced += n;
            }
            loc += sz as u64;
            blk_pos += blk_len;
            i += 1;
        }

        if produced < want && frag_idx != 0xFFFF_FFFF {
            let tail = file_size % bs;
            let tail_start = nblk * bs;
            let cur_off = off + produced;
            if tail > 0 && cur_off >= tail_start {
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
                // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
                let cb = unsafe { &mut *core::ptr::addr_of_mut!(CBUF) };
                if fsz2 > cb.len() { return None; }
                if !read_bytes(fstart, &mut cb[..fsz2]) { return None; }
                let s0 = cur_off - tail_start;
                let n = core::cmp::min(tail - s0, want - produced);
                // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
                let fb = unsafe { &mut *core::ptr::addr_of_mut!(FBUF) };
                if func {
                    // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
                    let cb2 = unsafe { &*core::ptr::addr_of!(CBUF) };
                    for k in 0..n {
                        let pos = block_off + s0 + k;
                        dst[produced + k] = if pos < fsz2 { cb2[pos] } else { 0 };
                    }
                } else {
                    let dn = inflate(&cb[..fsz2], fb)?;
                    // SAFETY: single-task no_std access to a program-lifetime static; this server never aliases it.
                    let fb2 = unsafe { &*core::ptr::addr_of!(FBUF) };
                    for k in 0..n {
                        let pos = block_off + s0 + k;
                        dst[produced + k] = if pos < dn { fb2[pos] } else { 0 };
                    }
                }
                produced += n;
            }
        }
        Some(produced)
    }

    /// Decode a whole file inode into `out`; returns length.
    fn read_file(&self, inode: &[u8], out: &mut [u8]) -> Option<usize> {
        let itype = rd16(inode, 0);
        if itype != 2 && itype != 9 { return None; } // type 2/9
        let bs = self.sb.block_size as usize;
        let ext = itype == 9;
        let (blocks_start, file_size, sizes_at) = Fs::file_layout(inode)?;
        let frag_idx = if ext { rd32(inode, 40) } else { rd32(inode, 20) };
        let block_off = rd32(inode, 24) as usize;
        let nblk = if frag_idx == 0xFFFF_FFFF { (file_size + bs - 1) / bs } else { file_size / bs };
        if file_size > out.len() { return None; }
        let mut loc = blocks_start;
        let mut produced = 0usize;
        // static CBUF (BSS), NOT a 128 KiB stack frame (x86 stack is 128 KiB total)
        let cb = unsafe { &mut *core::ptr::addr_of_mut!(CBUF) };
        for i in 0..nblk {
            let bsz = rd32(inode, sizes_at + i * 4);
            let sz = (bsz & 0xFFFFFF) as usize;
            let unc = bsz & (1 << 24) != 0;
            // per-block: low16=i, next16=sz, next16=produced low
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
                    // Inflate into a full block-sized scratch, then copy only what
                    // the file still needs. Passing out[produced..] directly lets a
                    // full block write past a shorter tail buffer (miniz overruns
                    // the client buffer near EOF -> store fault).
                    let blk = unsafe { &mut *core::ptr::addr_of_mut!(FBUF) };
                    let d = inflate(&cb[..sz], &mut blk[..])?;
                    let n = core::cmp::min(d, file_size - produced);
                    out[produced..produced + n].copy_from_slice(&blk[..n]);
                    produced += n;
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
                    let frag = unsafe { &mut *core::ptr::addr_of_mut!(FBUF) };
                    let dn = inflate(&cb[..fsz2], frag)?;
                    for k in 0..tail { if block_off + k < dn { out[produced + k] = frag[block_off + k]; } }
                }
                produced += tail;
            }
        }
        Some(core::cmp::min(produced, file_size))
    }

    /// Resolve a path starting from an arbitrary directory inode (per-session
    /// root). `..` is rejected: a session is confined to its root subtree.
    fn lookup_from(&self, root: u64, want: &[u8]) -> Option<(u64, u16)> {
        let mut cur = root;
        let mut ibuf = [0u8; NAME_MAX];
        let mut comps = SplitPath::new(want);
        let mut found_type = 1u16;
        while let Some(name) = comps.next() {
            if name.is_empty() { continue; }
            if name == b"." { continue; }
            if name == b".." { return None; } // never traverse out of the root
            self.inode(cur, &mut ibuf)?;
            if rd16(&ibuf[..], 0) != 1 { return None; }
            let block_idx = rd32(&ibuf, 16) as u64;
            let file_size = rd16(&ibuf, 24) as usize;
            let block_off = rd16(&ibuf, 26) as usize;
            if file_size < 4 { return None; }
            let total = file_size - 3;
            let mut dbuf_buf = [0u8; META_BS];
            let dbuf = &mut dbuf_buf[..];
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
            let mut dbuf_buf = [0u8; META_BS];
            let dbuf = &mut dbuf_buf[..];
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


// ---- per-client SESSION server (Genode File_system session) ----------------
// sqfs is READ-ONLY: reads are whole-file (path in the client's own buffer) so no
// per-session open-file handle is needed, but each client still gets its OWN
// endpoint + buffer — sessions are isolated and can be closed independently.
// ---- sqfs as a unified `Server` (per-client Genode File_system session) ------
const SESSROOT_MAX: usize = 32;
struct SqfsServer { fs: Fs, roots: [(u64, u64); SESSROOT_MAX] }

impl SqfsServer {
    /// Find the per-session root inode for request `req`. Unseen sessions get the
    /// global root. A session's root can only be set via SOP_SET_ROOT, which
    /// requires the caller's open-endpoint badge to equal name_hash(root_path).
    fn session_root(&self, req: &e::Request) -> u64 {
        for i in 0..SESSROOT_MAX {
            if self.roots[i].0 == req.session_id && self.roots[i].0 != 0 { return self.roots[i].1; }
        }
        self.fs.sb.root_inode
    }
    fn set_session_root(&mut self, label: u64, sid: u64, path: &[u8]) -> Result<u64, u32> {
        // Policy: the root must be delegated via a badged open-endpoint cap.
        if label == 0 || e::name_hash(path) != label { return Err(e::fs::ERR_INVAL); }
        match self.fs.lookup(path) {
            Some((iref, t)) if t == 1 || t == 8 => {
                let mut slot = None;
                for i in 0..SESSROOT_MAX {
                    if self.roots[i].0 == 0 || self.roots[i].0 == sid { slot = Some(i); break; }
                }
                if let Some(i) = slot { self.roots[i] = (sid, iref); }
                Ok(1)
            }
            _ => Err(e::fs::ERR_NOENT),
        }
    }
}

impl e::Server for SqfsServer {
    fn handle(&mut self, req: e::Request) -> e::Action {
        let mut ibuf = [0u8; INODE_MAX];
        let op = req.op;
        if op == e::fs::SOP_SET_ROOT {
            let req_label = req.label;
            let req_sid = req.session_id;
            let r = match req.data {
                Some(b) => {
                    let mut pbuf = [0u8; 256];
                    let pl = e::rd_cstr(b.as_slice(), 0).len().min(255);
                    pbuf[..pl].copy_from_slice(&e::rd_cstr(b.as_slice(), 0)[..pl]);
                    self.set_session_root(req_label, req_sid, &pbuf[..pl])
                }
                None => Err(e::fs::ERR_INVAL),
            };
            let rep = match r { Ok(v) => e::Reply::ok(v), Err(e) => e::Reply::err(e) };
            return e::Action::Reply(rep.word());
        }
        let root_ino = self.session_root(&req);
        let fs = &self.fs;
        let buf = req.data;
        // Every op returns Result<u64, errno>; encoded once at the end via the
        // unified reply envelope (bit63=error). This distinguishes "missing file"
        // (Err NOENT) from "0-byte file" (Ok(0)) — impossible with a raw 0.
        let r: Result<u64, u32> = if op == e::fs::SOP_SIZE {
            match buf {
                Some(b) => {
                    let mut pbuf = [0u8; 256];
                    let pl = e::rd_cstr(b.as_slice(), 0).len().min(255);
                    pbuf[..pl].copy_from_slice(&e::rd_cstr(b.as_slice(), 0)[..pl]);
                    match fs.lookup_from(root_ino, &pbuf[..pl]) {
                        Some((iref, _t)) => {
                            if fs.inode(iref, &mut ibuf[..]).is_some() {
                                let ty = rd16(&ibuf[..], 0);
                                if ty == 2 || ty == 9 { Ok(fs.file_size(&ibuf[..]) as u64) }
                                else { Err(e::fs::ERR_ISDIR) }
                            } else { Err(e::fs::ERR_IO) }
                        }
                        None => Err(e::fs::ERR_NOENT),
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            }
        } else if op == e::fs::SOP_READ {
            match buf {
                Some(mut b) => {
                    let mut pbuf = [0u8; 256];
                    let pl = e::rd_cstr(b.as_slice(), 0).len().min(255);
                    pbuf[..pl].copy_from_slice(&e::rd_cstr(b.as_slice(), 0)[..pl]);
                    match fs.lookup_from(root_ino, &pbuf[..pl]) {
                        None => Err(e::fs::ERR_NOENT),
                        Some((iref, _t)) => {
                            if fs.inode(iref, &mut ibuf[..]).is_none() { Err(e::fs::ERR_IO) }
                            else {
                                let ty = rd16(&ibuf[..], 0);
                                if ty != 2 && ty != 9 { Err(e::fs::ERR_ISDIR) }
                                else {
                                    let ino = ibuf.clone();
                                    let hdr = e::fs::SESS_HDR;
                                    if b.len() < hdr { Err(e::fs::ERR_INVAL) }
                                    else {
                                        let dst = &mut b.as_mut_slice()[hdr..];
                                        match fs.read_file(&ino[..], dst) {
                                            Some(n) => Ok(n as u64),
                                            None => Err(e::fs::ERR_IO),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            }
        } else if op == e::fs::SOP_STAT {
            match buf {
                Some(b) => {
                    let mut pbuf = [0u8; 256];
                    let pl = e::rd_cstr(b.as_slice(), 0).len().min(255);
                    pbuf[..pl].copy_from_slice(&e::rd_cstr(b.as_slice(), 0)[..pl]);
                    match fs.lookup_from(root_ino, &pbuf[..pl]) {
                        None => Err(e::fs::ERR_NOENT),
                        Some((iref, _t)) => {
                            if fs.inode(iref, &mut ibuf[..]).is_none() { Err(e::fs::ERR_IO) }
                            else {
                                let isdir = rd16(&ibuf[..], 0) == 1 || rd16(&ibuf[..], 0) == 8;
                                let sz = fs.file_size(&ibuf[..]);
                                Ok(e::Stat { is_dir: isdir, size: sz }.to_word())
                            }
                        }
                    }
                }
                None => Err(e::fs::ERR_INVAL),
            }
        } else if op == e::fs::SOP_OPEN_READ {
            Ok(1)
        } else {
            Err(e::fs::ERR_INVAL)
        };
        let rep = match r {
            Ok(v) => e::Reply::ok(v),
            Err(e) => e::Reply::err(e),
        };
        e::Action::Reply(rep.word())
    }
}

fn main() -> ! {
    e::log(UP);
    {
        use core::sync::atomic::Ordering;
        REQ_EP.store(match e::endpoint_named(manifest::endpoint::FS_REQ){Some(x)=>x,None=>{e::log(BAD);e::exit(1);}}, Ordering::Relaxed);
        DRV_REQ_EP.store(match e::endpoint_named(manifest::endpoint::FS_BLK_REQ){Some(x)=>x,None=>{e::log(BAD);e::exit(1);}}, Ordering::Relaxed);
        DRV_REP_EP.store(match e::endpoint_named(manifest::endpoint::FS_BLK_REP){Some(x)=>x,None=>{e::log(BAD);e::exit(1);}}, Ordering::Relaxed);
    }
    // Disk-I/O DMA region (blk driver DMAs a whole block here); independent of
    // client sessions. Prefer the 256 KiB SharedRegion; fall back to a 1-page
    // SharedPage if an older boot chain granted only that.
    let (page_va, page_len) = match e::cap_slot_named(e::CAP_REGION, b"blk-data") {
        Some(slot) => {
            let va = match e::region_map(slot) { Some(p) => p, None => { e::log(BAD); e::exit(1); } };
            (va, DMA_REGION_BYTES)
        }
        None => {
            let slot = match e::cap_slot_named(e::CAP_SHAREDPAGE, b"blk-data") { Some(s) => s, None => { e::log(BAD); e::exit(1); } };
            let va = match e::map_shared(slot) { Some(p) => p, None => { e::log(BAD); e::exit(1); } };
            (va, 4096)
        }
    };
    // SAFETY: single-task static, written once at startup.
    unsafe { PG = page_va; PG_LEN = page_len; }
    let fs = match Fs::load() { Some(f) => f, None => { e::log(BAD); e::exit(1); } };
    e::log(PARSED);
    e::serve_server_session(req_ep(), SqfsServer { fs, roots: [(0, 0); SESSROOT_MAX] })
}

easyrt::easy_entry!(main);
