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
struct Ent {
    path_off: u32,
    path_len: u32,
    kind: u8,
    mode: u32,
    size: u32,
    data_off: u32,
}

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
pub trait BlobReader {
    /// Read `out.len()` bytes at absolute blob offset `off`; returns bytes read.
    fn read_blob(&mut self, off: u64, out: &mut [u8]) -> usize;
}

pub struct BlobFs<R: BlobReader> {
    rd: R,
    len: u64,
    n: u32,
    tbl: u64,
    data_off: u64,
}

fn rd64b(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([b[o], b[o+1], b[o+2], b[o+3], b[o+4], b[o+5], b[o+6], b[o+7]])
}

impl<R: BlobReader> BlobFs<R> {
    pub fn new(mut rd: R, len: u64) -> Option<BlobFs<R>> {
        let mut hdr = [0u8; 32];
        if rd.read_blob(0, &mut hdr) < 32 || &hdr[0..8] != MAGIC { return None; }
        let n = rd32(&hdr, 8);
        let tbl = rd32(&hdr, 12) as u64;
        let data_off = rd32(&hdr, 16) as u64;
        if tbl < 32 || n > 200_000 || tbl + (n as u64) * 24 > len || data_off > len { return None; }
        Some(BlobFs { rd, len, n, tbl, data_off })
    }
    fn ent(&mut self, i: usize) -> Option<Ent> {
        let mut b = [0u8; 24];
        if self.rd.read_blob(self.tbl + (i as u64) * 24, &mut b) < 24 { return None; }
        Some(Ent { path_off: rd32(&b, 0), path_len: rd32(&b, 4), kind: b[8], mode: rd32(&b, 12), size: rd32(&b, 16), data_off: rd32(&b, 20) })
    }
    fn path_is(&mut self, e: &Ent, canon: &[u8]) -> bool {
        if e.path_len as usize != canon.len() { return false; }
        let mut b = [0u8; 512];
        let l = e.path_len as usize;
        if l > b.len() { return false; }
        if self.rd.read_blob(e.path_off as u64, &mut b[..l]) < l { return false; }
        &b[..l] == canon
    }
    fn find(&mut self, canon: &[u8]) -> Option<usize> {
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
            if self.rd.read_blob(e.path_off as u64, &mut cp[..cl]) < cl { continue; }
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
