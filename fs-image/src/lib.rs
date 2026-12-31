//! fs-image — read-only filesystem backend and server for CUBEIMG1 images.
//!
//! `ImageFs` implements [`easy_svc::fs::Lower`] over an in-memory CUBEIMG1
//! image (produced by `easy-os-cube/tools/cubepack.py` or `cube_rs`), so the
//! exact same code runs in the ring-3 server (`main.rs`) and in host tests.
//!
//! CUBEIMG1 layout (little-endian):
//!   header (32 B): magic[8]="CUBEIMG1" | u32 n | u32 table_off |
//!                  u32 data_off | u32 reserved | u64 reserved
//!   entries (n * 24 B): u32 path_off | u32 path_len | u8 kind | u8 pad[3] |
//!                       u32 mode | u32 size | u32 data_off
//!   path blob and data blob follow (offsets are absolute image offsets).
//!   kind: 0 file, 1 dir, 2 symlink (data = target). Paths are absolute,
//!   normalized, no trailing slash (root is "/").

#![no_std]
#![allow(unsafe_code)]

pub mod service;

#[cfg(test)]
extern crate std;

use easy_svc::errno;
use easy_svc::fs::{self, Lower, KIND_DIR, KIND_FILE, KIND_SYMLINK, PATH_MAX};

pub const MAGIC: &[u8; 8] = b"CUBEIMG1";

#[derive(Clone, Copy)]
#[allow(dead_code)]
struct Ent {
    path_off: u32,
    path_len: u32,
    kind: u8,
    mode: u32,
    size: u32,
    data_off: u32,
}

#[allow(dead_code)]
pub struct ImageFs<'a> {
    img: &'a [u8],
    ent_off: usize,
    ent_n: usize,
}

fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

impl<'a> ImageFs<'a> {
    /// Parse a CUBEIMG1 image. Returns `None` when the header/table/entries are
    /// invalid or out of bounds.
    pub fn new(img: &'a [u8]) -> Option<ImageFs<'a>> {
        if img.len() < 32 || &img[0..8] != MAGIC { return None; }
        let n = rd32(img, 8) as usize;
        let tbl = rd32(img, 12) as usize;
        let data_off = rd32(img, 16) as usize;
        if tbl < 32 || n > 200_000 || tbl.checked_add(n.checked_mul(24)?)? > img.len() { return None; }
        if data_off > img.len() { return None; }
        for i in 0..n {
            let o = tbl + i * 24;
            let po = rd32(img, o) as usize;
            let pl = rd32(img, o + 4) as usize;
            let size = rd32(img, o + 16) as usize;
            let doff = rd32(img, o + 20) as usize;
            if po.checked_add(pl)? > img.len() || doff.checked_add(size)? > img.len() { return None; }
        }
        Some(ImageFs { img, ent_off: tbl, ent_n: n })
    }

    pub fn entry_count(&self) -> usize { self.ent_n }

    fn ent(&self, i: usize) -> Ent {
        let o = self.ent_off + i * 24;
        let b = self.img;
        Ent {
            path_off: rd32(b, o),
            path_len: rd32(b, o + 4),
            kind: b[o + 8],
            mode: rd32(b, o + 12),
            size: rd32(b, o + 16),
            data_off: rd32(b, o + 20),
        }
    }
    fn ent_path(&self, e: &Ent) -> &'a [u8] {
        let o = e.path_off as usize;
        let l = e.path_len as usize;
        if o + l > self.img.len() { return b""; }
        &self.img[o..o + l]
    }
    fn find(&self, canon: &[u8]) -> Option<usize> {
        for i in 0..self.ent_n {
            let e = self.ent(i);
            let p = self.ent_path(&e);
            let p = if p.is_empty() { b"/".as_slice() } else { p };
            if p == canon { return Some(i); }
        }
        None
    }
    fn lookup(&self, canon: &[u8]) -> Result<Ent, u32> {
        let i = self.find(canon).ok_or(errno::ENOENT)?;
        Ok(self.ent(i))
    }

    /// Resolve a canonical absolute path, following symlinks along the way
    /// (including the final component). Returns the canonical target path.
    fn resolve(&self, canon: &[u8]) -> Result<([u8; PATH_MAX], usize), u32> {
        let mut cur = [0u8; PATH_MAX];
        let mut clen = canon.len();
        if clen == 0 || clen > PATH_MAX { return Err(errno::ENAMETOOLONG); }
        cur[..clen].copy_from_slice(canon);
        let mut depth = 0u32;
        loop {
            let mut p = [0u8; PATH_MAX];
            let mut n = 0usize;
            let mut i = 0usize;
            let mut restarted = false;
            while i < clen {
                while i < clen && cur[i] == b'/' { i += 1; }
                if i >= clen { break; }
                let st = i;
                while i < clen && cur[i] != b'/' { i += 1; }
                let comp = &cur[st..i];
                if n == 0 || p[n - 1] != b'/' {
                    if n >= PATH_MAX { return Err(errno::ENAMETOOLONG); }
                    p[n] = b'/'; n += 1;
                }
                if n + comp.len() > PATH_MAX { return Err(errno::ENAMETOOLONG); }
                p[n..n + comp.len()].copy_from_slice(comp);
                n += comp.len();
                if let Some(idx) = self.find(&p[..n]) {
                    let e = self.ent(idx);
                    if e.kind == KIND_SYMLINK {
                        depth += 1;
                        if depth > 40 { return Err(errno::ELOOP); }
                        let target = &self.img[e.data_off as usize..(e.data_off + e.size) as usize];
                        let mut next = [0u8; PATH_MAX];
                        let nn;
                        if target.first() == Some(&b'/') {
                            if target.len() > PATH_MAX { return Err(errno::ENAMETOOLONG); }
                            next[..target.len()].copy_from_slice(target);
                            nn = target.len();
                        } else {
                            // relative: parent of the component + target
                            let mut pn = n;
                            while pn > 1 && p[pn - 1] != b'/' { pn -= 1; }
                            if pn > 1 { pn -= 1; }
                            // drop a trailing slash on the parent, then add exactly one
                            if pn > 1 && p[pn - 1] == b'/' { pn -= 1; }
                            if pn + 1 + target.len() > PATH_MAX { return Err(errno::ENAMETOOLONG); }
                            next[..pn].copy_from_slice(&p[..pn]);
                            next[pn] = b'/';
                            next[pn + 1..pn + 1 + target.len()].copy_from_slice(target);
                            nn = pn + 1 + target.len();
                        }
                        // append the unconsumed tail of cur (starting at '/')
                        let tail_len = clen - i;
                        let mut full = [0u8; PATH_MAX];
                        if nn + tail_len > PATH_MAX { return Err(errno::ENAMETOOLONG); }
                        full[..nn].copy_from_slice(&next[..nn]);
                        full[nn..nn + tail_len].copy_from_slice(&cur[i..clen]);
                        cur = full;
                        clen = nn + tail_len;
                        restarted = true;
                        break;
                    }
                }
            }
            if !restarted {
                if n == 0 { p[0] = b'/'; n = 1; }
                return Ok((p, n));
            }
        }
    }
}

impl<'a> Lower for ImageFs<'a> {
    fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
        let (p, n) = self.resolve(path)?;
        let e = self.lookup(&p[..n])?;
        Ok((e.kind, e.size as u64))
    }

    fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let (p, n) = self.resolve(path)?;
        let e = self.lookup(&p[..n])?;
        if e.kind == KIND_DIR { return Err(errno::EISDIR); }
        let size = e.size as usize;
        if off >= size { return Ok(0); }
        let k = core::cmp::min(out.len(), size - off);
        let src = &self.img[e.data_off as usize + off..e.data_off as usize + off + k];
        out[..k].copy_from_slice(src);
        Ok(k)
    }

    fn readlink(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        // resolve everything except the final component
        let (cp, cn) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &cp[..cn];
        let parent = fs::parent(canon);
        let name = fs::basename(canon);
        let (pp, pn) = self.resolve(parent)?;
        let mut full = [0u8; PATH_MAX];
        let mut m = pn;
        full[..m].copy_from_slice(&pp[..m]);
        if m == 0 || full[m - 1] != b'/' {
            if m >= PATH_MAX { return Err(errno::ENAMETOOLONG); }
            full[m] = b'/'; m += 1;
        }
        if m + name.len() > PATH_MAX { return Err(errno::ENAMETOOLONG); }
        full[m..m + name.len()].copy_from_slice(name);
        m += name.len();
        let e = self.lookup(&full[..m])?;
        if e.kind != KIND_SYMLINK { return Err(errno::EINVAL); }
        let k = core::cmp::min(out.len(), e.size as usize);
        out[..k].copy_from_slice(&self.img[e.data_off as usize..e.data_off as usize + k]);
        Ok(k)
    }

    fn readdir(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let (p, n) = self.resolve(path)?;
        let dir = &p[..n];
        let i = self.find(dir).ok_or(errno::ENOENT)?;
        if self.ent(i).kind != KIND_DIR { return Err(errno::ENOTDIR); }
        let mut off = 0usize;
        for k in 0..self.ent_n {
            if k == i { continue; }
            let e = self.ent(k);
            let cp = self.ent_path(&e);
            let name: &[u8] = if dir == b"/" {
                if cp.len() > 1 && cp[0] == b'/' && !cp[1..].contains(&b'/') { &cp[1..] } else { continue; }
            } else if cp.len() > dir.len() + 1 && &cp[..dir.len()] == dir && cp[dir.len()] == b'/'
                && !cp[dir.len() + 1..].contains(&b'/') {
                &cp[dir.len() + 1..]
            } else { continue; };
            if name.is_empty() || name.len() > 255 { continue; }
            if off + 2 + name.len() > out.len() { break; }
            out[off] = e.kind;
            out[off + 1] = name.len() as u8;
            out[off + 2..off + 2 + name.len()].copy_from_slice(name);
            off += 2 + name.len();
        }
        Ok(off)
    }
}

// Keep KIND_FILE referenced so the module documents all three kinds.
const _: u8 = KIND_FILE;



/// Disk-backed CUBEIMG1 backend: reads the image blob on demand through a
/// content-store reader (e.g. the `store` server's IF_STORE endpoint). The
/// rootfs is NOT embedded in any service ELF and not mapped as one big frame.
///
/// For large rootfses (tens of thousands of entries) a per-lookup linear scan
/// of the on-disk entry table is far too slow (each entry costs an IF_STORE
/// round trip). When a cache arena is provided (`new_cached`), the entry table
/// and path blob are loaded once into that arena and an open-addressing hash
/// table (32-bit hash + entry index per slot) is built, so a lookup is O(1)
/// in-memory probes plus at most one data read; readdir scans the cached
/// metadata without any IPC. Without an arena the old on-demand path is kept.
pub trait BlobReader {
    /// Read `out.len()` bytes at absolute blob offset `off`; returns bytes read.
    fn read_blob(&mut self, off: u64, out: &mut [u8]) -> usize;
}

/// Per-entry metadata layout inside the cache arena == the on-disk CUBEIMG1
/// 24-byte entry record (path_off, path_len, kind, mode, size, data_off).
const ENTRY_BYTES: usize = 24;
/// Hash slot: u32 hash, u32 entry_index+1 (0 = empty).
const SLOT_BYTES: usize = 8;

#[allow(dead_code)]
struct BlobCache {
    arena: *mut u8,
    arena_len: usize,
    slots_off: usize,
    slots_n: usize,
    entries_off: usize,
    entries_n: usize,
    paths_off: usize,
    paths_base: u64,
    paths_len: usize,
    paths_cached: bool,
}

impl BlobCache {
    unsafe fn bytes<'a>(&self, off: usize, len: usize) -> &'a [u8] {
        if off + len > self.arena_len { return &[]; }
        core::slice::from_raw_parts(self.arena.add(off), len)
    }
    unsafe fn bytes_mut<'a>(&self, off: usize, len: usize) -> &'a mut [u8] {
        core::slice::from_raw_parts_mut(self.arena.add(off), len)
    }
}

fn align8(v: usize) -> usize { (v + 7) & !7 }

fn path_hash32(p: &[u8]) -> u32 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in p {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let x = (h ^ (h >> 32)) as u32;
    if x == 0 { 1 } else { x }
}

#[allow(dead_code)]
pub struct BlobFs<R: BlobReader> {
    rd: R,
    len: u64,
    n: u32,
    tbl: u64,
    data_off: u64,
    cache: Option<BlobCache>,
}

#[allow(dead_code)]
fn rd64b(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([b[o], b[o+1], b[o+2], b[o+3], b[o+4], b[o+5], b[o+6], b[o+7]])
}

impl<R: BlobReader> BlobFs<R> {
    /// On-demand backend (no metadata cache). Kept for host tests and small
    /// images / embedded callers without an arena.
    pub fn new(mut rd: R, len: u64) -> Option<BlobFs<R>> {
        let (n, tbl, data_off) = Self::read_header(&mut rd, len)?;
        Some(BlobFs { rd, len, n, tbl, data_off, cache: None })
    }

    fn read_header(rd: &mut R, len: u64) -> Option<(u32, u64, u64)> {
        let mut hdr = [0u8; 32];
        if rd.read_blob(0, &mut hdr) < 32 || &hdr[0..8] != MAGIC { return None; }
        let n = rd32(&hdr, 8);
        let tbl = rd32(&hdr, 12) as u64;
        let data_off = rd32(&hdr, 16) as u64;
        if tbl < 32 || n > 200_000 || tbl + (n as u64) * ENTRY_BYTES as u64 > len || data_off > len { return None; }
        Some((n, tbl, data_off))
    }

    /// Cached backend: uses `arena` (a 2 MiB-aligned RAM slice owned by the
    /// caller, e.g. mapped untrusted/untyped Frames) for the entry table, path
    /// blob and hash table. Falls back to the on-demand path if the arena is
    /// too small for the image (never silently mis-indexes).
    pub fn new_cached(mut rd: R, len: u64, arena: &'static mut [u8]) -> Option<BlobFs<R>> {
        let (n, tbl, data_off) = Self::read_header(&mut rd, len)?;
        let n_us = n as usize;
        let min_slots = 16usize;
        let want_slots = (n_us.saturating_mul(2)).next_power_of_two().max(min_slots);
        let arena_len = arena.len();
        let entries_off = align8(want_slots * SLOT_BYTES);
        let entries_bytes = n_us * ENTRY_BYTES;
        let paths_off = align8(entries_off + entries_bytes);
        if entries_off + entries_bytes > arena_len || want_slots * SLOT_BYTES > arena_len {
            return Some(BlobFs { rd, len, n, tbl, data_off, cache: None });
        }
        // 1) Load the whole entry table in one (chunked) blob read.
        let entries_area = unsafe { core::slice::from_raw_parts_mut(arena.as_mut_ptr().add(entries_off), entries_bytes) };
        if rd.read_blob(tbl, entries_area) < entries_bytes {
            return None;
        }
        // Validate entries and find the contiguous path region span.
        let mut min_off = u64::MAX;
        let mut max_end = 0u64;
        let mut bad = false;
        for i in 0..n_us {
            let b = &entries_area[i * ENTRY_BYTES..(i + 1) * ENTRY_BYTES];
            let po = rd32(b, 0) as u64;
            let pl = rd32(b, 4) as u64;
            let size = rd32(b, 16) as u64;
            let doff = rd32(b, 20) as u64;
            if po + pl > len || doff + size > len { bad = true; break; }
            if pl > 0 {
                if po < min_off { min_off = po; }
                if po + pl > max_end { max_end = po + pl; }
            }
        }
        if bad { return None; }
        let mut paths_cached = false;
        let mut paths_base = 0u64;
        let mut paths_len = 0usize;
        if min_off != u64::MAX && max_end > min_off {
            let span = (max_end - min_off) as usize;
            if paths_off + span <= arena_len {
                let dst = unsafe { core::slice::from_raw_parts_mut(arena.as_mut_ptr().add(paths_off), span) };
                if rd.read_blob(min_off, dst) >= span {
                    paths_cached = true;
                    paths_base = min_off;
                    paths_len = span;
                }
            }
        }
        let cache = BlobCache {
            arena: arena.as_mut_ptr(),
            arena_len,
            slots_off: 0,
            slots_n: want_slots,
            entries_off,
            entries_n: n_us,
            paths_off,
            paths_base,
            paths_len,
            paths_cached,
        };
        // 2) Build the path -> entry hash table (open addressing, linear probe).
        let slots_bytes = want_slots * SLOT_BYTES;
        unsafe {
            for b in cache.bytes_mut(0, slots_bytes) { *b = 0; }
        }
        let mut tmp = [0u8; 512];
        for i in 0..n_us {
            let e = unsafe { Self::cache_ent(&cache, i)? };
            let mut pbuf: &[u8] = &[];
            if paths_cached {
                // Path offset within the cached path region.
                let rel = e.path_off as u64;
                if rel >= paths_base && rel + e.path_len as u64 <= paths_base + paths_len as u64 {
                    let o = paths_off + (rel - paths_base) as usize;
                    pbuf = unsafe { cache.bytes(o, e.path_len as usize) };
                }
            }
            if pbuf.is_empty() && e.path_len > 0 {
                let l = (e.path_len as usize).min(tmp.len());
                if rd.read_blob(e.path_off as u64, &mut tmp[..l]) < l { return None; }
                pbuf = &tmp[..l];
            }
            let h = path_hash32(pbuf);
            let mut slot = (h as usize) & (want_slots - 1);
            loop {
                let sb = unsafe { cache.bytes_mut(slot * SLOT_BYTES, SLOT_BYTES) };
                let cur_idx = u32::from_le_bytes([sb[4], sb[5], sb[6], sb[7]]);
                if cur_idx == 0 {
                    sb[0..4].copy_from_slice(&h.to_le_bytes());
                    sb[4..8].copy_from_slice(&((i as u32) + 1).to_le_bytes());
                    break;
                }
                slot = (slot + 1) & (want_slots - 1);
            }
        }
        Some(BlobFs { rd, len, n, tbl, data_off, cache: Some(cache) })
    }

    unsafe fn cache_ent(c: &BlobCache, i: usize) -> Option<Ent> {
        if i >= c.entries_n { return None; }
        let b = c.bytes(c.entries_off + i * ENTRY_BYTES, ENTRY_BYTES);
        if b.len() < ENTRY_BYTES { return None; }
        Some(Ent {
            path_off: rd32(b, 0), path_len: rd32(b, 4), kind: b[8], mode: rd32(b, 12),
            size: rd32(b, 16), data_off: rd32(b, 20),
        })
    }

    unsafe fn cache_path<'a>(c: &'a BlobCache, e: &Ent) -> Option<&'a [u8]> {
        if !c.paths_cached { return None; }
        let po = e.path_off as u64;
        if e.path_len > PATH_MAX as u32 { return None; }
        if po < c.paths_base || po + e.path_len as u64 > c.paths_base + c.paths_len as u64 { return None; }
        Some(c.bytes(c.paths_off + (po - c.paths_base) as usize, e.path_len as usize))
    }

    fn ent(&mut self, i: usize) -> Option<Ent> {
        if let Some(c) = self.cache.as_ref() {
            return unsafe { Self::cache_ent(c, i) };
        }
        let mut b = [0u8; ENTRY_BYTES];
        if self.rd.read_blob(self.tbl + (i as u64) * ENTRY_BYTES as u64, &mut b) < ENTRY_BYTES { return None; }
        Some(Ent { path_off: rd32(&b, 0), path_len: rd32(&b, 4), kind: b[8], mode: rd32(&b, 12), size: rd32(&b, 16), data_off: rd32(&b, 20) })
    }
    fn read_path(&mut self, e: &Ent, out: &mut [u8]) -> usize {
        let l = (e.path_len as usize).min(out.len());
        if let Some(c) = self.cache.as_ref() {
            if let Some(p) = unsafe { Self::cache_path(c, e) } {
                let k = l.min(p.len());
                out[..k].copy_from_slice(&p[..k]);
                return k;
            }
        }
        self.rd.read_blob(e.path_off as u64, &mut out[..l]).min(l)
    }
    fn path_is(&mut self, e: &Ent, canon: &[u8]) -> bool {
        if e.path_len as usize != canon.len() { return false; }
        if let Some(c) = self.cache.as_ref() {
            if let Some(p) = unsafe { Self::cache_path(c, e) } {
                return p == canon;
            }
        }
        let mut b = [0u8; 512];
        let l = e.path_len as usize;
        if l > b.len() { return false; }
        if self.rd.read_blob(e.path_off as u64, &mut b[..l]) < l { return false; }
        &b[..l] == canon
    }
    fn find(&mut self, canon: &[u8]) -> Option<usize> {
        if let Some(c) = self.cache.as_ref() {
            let h = path_hash32(canon);
            let n = c.entries_n;
            let slots = c.slots_n;
            if slots == 0 { return None; }
            let mut slot = (h as usize) & (slots - 1);
            let mut probes = 0usize;
            loop {
                if probes >= slots { return None; }
                probes += 1;
                let sb = unsafe { c.bytes(slot * SLOT_BYTES, SLOT_BYTES) };
                if sb.len() < SLOT_BYTES { return None; }
                let sh = u32::from_le_bytes([sb[0], sb[1], sb[2], sb[3]]);
                let idxp = u32::from_le_bytes([sb[4], sb[5], sb[6], sb[7]]);
                if idxp == 0 { return None; }
                if sh == h {
                    let idx = (idxp - 1) as usize;
                    if idx < n {
                        if let Some(e) = unsafe { Self::cache_ent(c, idx) } {
                            let plen = e.path_len as usize;
                            let mut ok = plen == canon.len();
                            if ok {
                                if let Some(p) = unsafe { Self::cache_path(c, &e) } {
                                    ok = p == canon;
                                } else {
                                    let mut b = [0u8; 512];
                                    if plen <= b.len() && self.rd.read_blob(e.path_off as u64, &mut b[..plen]) >= plen {
                                        ok = &b[..plen] == canon;
                                    } else { ok = false; }
                                }
                            }
                            if ok { return Some(idx); }
                        }
                    }
                }
                slot = (slot + 1) & (slots - 1);
            }
        }
        for i in 0..self.n as usize {
            let e = self.ent(i)?;
            if self.path_is(&e, canon) { return Some(i); }
        }
        None
    }
    fn lookup(&mut self, canon: &[u8]) -> Result<Ent, u32> {
        let i = self.find(canon).ok_or(errno::ENOENT)?;
        self.ent(i).ok_or(errno::EIO)
    }
    fn resolve(&mut self, canon: &[u8]) -> Result<([u8; PATH_MAX], usize), u32> {
        let mut cur = [0u8; PATH_MAX];
        let clen = canon.len();
        if clen == 0 || clen > PATH_MAX { return Err(errno::ENAMETOOLONG); }
        cur[..clen].copy_from_slice(canon);
        let mut depth = 0u32;
        loop {
            let mut p = [0u8; PATH_MAX];
            let mut n = 0usize;
            let mut i = 0usize;
            let restarted = false;
            while i < clen {
                while i < clen && cur[i] == b'/' { i += 1; }
                if i >= clen { break; }
                let st = i;
                while i < clen && cur[i] != b'/' { i += 1; }
                let comp = &cur[st..i];
                if n == 0 || p[n - 1] != b'/' {
                    if n >= PATH_MAX { return Err(errno::ENAMETOOLONG); }
                    p[n] = b'/'; n += 1;
                }
                if n + comp.len() > PATH_MAX { return Err(errno::ENAMETOOLONG); }
                p[n..n + comp.len()].copy_from_slice(comp);
                n += comp.len();
                if let Some(idx) = self.find(&p[..n]) {
                    let e = self.ent(idx).ok_or(errno::EIO)?;
                    if e.kind == KIND_SYMLINK {
                        depth += 1;
                        if depth > 40 { return Err(errno::ELOOP); }
                        let mut target = [0u8; PATH_MAX];
                        let tl = e.size as usize;
                        if tl > PATH_MAX { return Err(errno::ENAMETOOLONG); }
                        if self.rd.read_blob(e.data_off as u64, &mut target[..tl]) < tl { return Err(errno::EIO); }
                        let target = &target[..tl];
                        let mut next = [0u8; PATH_MAX];
                        let nn;
                        if target.first() == Some(&b'/') {
                            next[..tl].copy_from_slice(target); nn = tl;
                        } else {
                            let mut pn = n;
                            while pn > 1 && p[pn - 1] != b'/' { pn -= 1; }
                            if pn > 1 { pn -= 1; }
                            if pn > 1 && p[pn - 1] == b'/' { pn -= 1; }
                            if pn + 1 + tl > PATH_MAX { return Err(errno::ENAMETOOLONG); }
                            next[..pn].copy_from_slice(&p[..pn]);
                            next[pn] = b'/';
                            next[pn + 1..pn + 1 + tl].copy_from_slice(target);
                            nn = pn + 1 + tl;
                        }
                        let tail_len = clen - i;
                        let mut full = [0u8; PATH_MAX];
                        if nn + tail_len > PATH_MAX { return Err(errno::ENAMETOOLONG); }
                        full[..nn].copy_from_slice(&next[..nn]);
                        full[nn..nn + tail_len].copy_from_slice(&cur[i..clen]);
                        cur = full;
                        // clen is immutable binding; use a mutable shadow below
                        let _ = clen;
                        return self.resolve(&cur[..nn + tail_len]);
                    }
                }
            }
            if !restarted {
                if n == 0 { p[0] = b'/'; n = 1; }
                return Ok((p, n));
            }
        }
    }
}

impl<R: BlobReader> Lower for BlobFs<R> {
    fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
        let (p, n) = self.resolve(path)?;
        let e = self.lookup(&p[..n])?;
        Ok((e.kind, e.size as u64))
    }
    fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let (p, n) = self.resolve(path)?;
        let e = self.lookup(&p[..n])?;
        if e.kind == KIND_DIR { return Err(errno::EISDIR); }
        let size = e.size as usize;
        if off >= size { return Ok(0); }
        let k = core::cmp::min(out.len(), size - off);
        let got = self.rd.read_blob(e.data_off as u64 + off as u64, &mut out[..k]);
        Ok(got)
    }
    fn readlink(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let (cp, cn) = fs::norm_path(path).ok_or(errno::ENAMETOOLONG)?;
        let canon = &cp[..cn];
        let parent = fs::parent(canon);
        let name = fs::basename(canon);
        let (pp, pn) = self.resolve(parent)?;
        let mut full = [0u8; PATH_MAX];
        let mut m = pn;
        full[..m].copy_from_slice(&pp[..m]);
        if m == 0 || full[m - 1] != b'/' {
            if m >= PATH_MAX { return Err(errno::ENAMETOOLONG); }
            full[m] = b'/'; m += 1;
        }
        if m + name.len() > PATH_MAX { return Err(errno::ENAMETOOLONG); }
        full[m..m + name.len()].copy_from_slice(name);
        m += name.len();
        let e = self.lookup(&full[..m])?;
        if e.kind != KIND_SYMLINK { return Err(errno::EINVAL); }
        let k = core::cmp::min(out.len(), e.size as usize);
        let got = self.rd.read_blob(e.data_off as u64, &mut out[..k]);
        Ok(got)
    }
    fn readdir(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let (p, n) = self.resolve(path)?;
        let dir = &p[..n];
        let i = self.find(dir).ok_or(errno::ENOENT)?;
        let de = self.ent(i).ok_or(errno::EIO)?;
        if de.kind != KIND_DIR { return Err(errno::ENOTDIR); }
        let mut off = 0usize;
        for k in 0..self.n as usize {
            if k == i { continue; }
            let e = match self.ent(k) { Some(e) => e, None => continue };
            let mut cp = [0u8; 256];
            let cl = e.path_len as usize;
            if cl == 0 || cl > cp.len() { continue; }
            if self.read_path(&e, &mut cp[..cl]) < cl { continue; }
            let cp = &cp[..cl];
            let name: &[u8] = if dir == b"/" {
                if cp.len() > 1 && cp[0] == b'/' && !cp[1..].contains(&b'/') { &cp[1..] } else { continue; }
            } else if cp.len() > dir.len() + 1 && &cp[..dir.len()] == dir && cp[dir.len()] == b'/'
                && !cp[dir.len() + 1..].contains(&b'/') {
                &cp[dir.len() + 1..]
            } else { continue; };
            if name.is_empty() || name.len() > 255 { continue; }
            if off + 2 + name.len() > out.len() { break; }
            out[off] = e.kind;
            out[off + 1] = name.len() as u8;
            out[off + 2..off + 2 + name.len()].copy_from_slice(name);
            off += 2 + name.len();
        }
        Ok(off)
    }
}

#[cfg(test)]
mod tests_host;
