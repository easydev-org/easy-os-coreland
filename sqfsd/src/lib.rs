//! fs-sqfs — read-only SquashFS v4 backend (`Lower`).
//!
//! Supports the common squashfs v4 layout produced by `mksquashfs`:
//!   * gzip/zlib and uncompressed metadata blocks and data blocks;
//!   * basic (type 2) and extended (type 9) file inodes, symlinks (3/10),
//!     directories (1/8);
//!   * data blocks + fragments;
//!   * timestamps/uid/gid are ignored (STAT only carries kind + size).
//! It reads the image through the [`Image`] trait, so the same code works over
//! a mapped frame in the ring-3 server and an in-memory buffer in host tests.

#![no_std]
#![allow(unsafe_code)]

pub mod service;

#[cfg(test)]
extern crate std;

use easy_svc::errno;
use easy_svc::fs::{Lower, KIND_DIR, KIND_FILE, KIND_SYMLINK};

pub const MAGIC: u32 = 0x7371_7368; // "hsqs"
const META_BS: usize = 8192;
const MAX_BLOCK: usize = 128 * 1024;
const NAME_MAX: usize = 512;

/// Byte source for the filesystem image.
pub trait Image {
    /// Read `out.len()` bytes at byte offset `off`; returns false on error.
    fn read_at(&mut self, off: u64, out: &mut [u8]) -> Result<(), ()>;
    fn len(&self) -> u64;
}

struct Scratch {
    cbuf: [u8; MAX_BLOCK],
    fbuf: [u8; MAX_BLOCK],
}
static mut SCRATCH: Scratch = Scratch { cbuf: [0; MAX_BLOCK], fbuf: [0; MAX_BLOCK] };
static SCRATCH_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
struct Guard;
impl Guard {
    fn acquire() -> Guard {
        while SCRATCH_LOCK.compare_exchange(false, true, core::sync::atomic::Ordering::Acquire,
            core::sync::atomic::Ordering::Relaxed).is_err() { core::hint::spin_loop(); }
        Guard
    }
    fn get(&mut self) -> &mut Scratch { unsafe { &mut *core::ptr::addr_of_mut!(SCRATCH) } }
}
impl Drop for Guard {
    fn drop(&mut self) { SCRATCH_LOCK.store(false, core::sync::atomic::Ordering::Release); }
}

#[derive(Clone, Copy)]
struct Sb {
    block_size: u32,
    comp: u16,
    #[allow(dead_code)]
    frag_count: u32,
    root_inode: u64,
    inode_tbl: u64,
    dir_tbl: u64,
    frag_tbl: u64,
}

pub struct SqfsFs<I: Image> {
    img: I,
    sb: Sb,
}

fn rd16(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }
fn rd32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) }
fn rd64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7]])
}

fn inflate(src: &[u8], dst: &mut [u8]) -> Option<usize> {
    miniz_oxide::inflate::decompress_slice_iter_to_slice(
        dst, core::iter::once(src), true, true).ok()
}

impl<I: Image> SqfsFs<I> {
    pub fn new(mut img: I) -> Option<SqfsFs<I>> {
        let mut b = [0u8; 96];
        img.read_at(0, &mut b).ok()?;
        if rd32(&b, 0) != MAGIC { return None; }
        let comp = rd16(&b, 20);
        if comp != 0 && comp != 1 { return None; } // uncompressed or gzip only
        let sb = Sb {
            block_size: rd32(&b, 12),
            comp,
            frag_count: rd32(&b, 16),
            root_inode: rd64(&b, 32),
            inode_tbl: rd64(&b, 64),
            dir_tbl: rd64(&b, 72),
            frag_tbl: rd64(&b, 80),
        };
        if sb.block_size == 0 || sb.block_size as usize > MAX_BLOCK || sb.block_size & (sb.block_size - 1) != 0 {
            return None;
        }
        Some(SqfsFs { img, sb })
    }

    /// Read + optionally decompress one metadata block at `pos`.
    /// Returns `(decompressed_len, next_pos)`.
    fn meta_block(&mut self, pos: u64, out: &mut [u8]) -> Option<(usize, u64)> {
        let mut h = [0u8; 2];
        self.img.read_at(pos, &mut h).ok()?;
        let hv = rd16(&h, 0) as usize;
        let size = hv & 0x7FFF;
        let unc = hv & 0x8000 != 0;
        if size > META_BS || size > out.len() { return None; }
        let mut raw = [0u8; META_BS];
        self.img.read_at(pos + 2, &mut raw[..size]).ok()?;
        if unc {
            out[..size].copy_from_slice(&raw[..size]);
            Some((size, pos + 2 + size as u64))
        } else if self.sb.comp == 1 {
            let n = inflate(&raw[..size], out)?;
            Some((n, pos + 2 + size as u64))
        } else { None }
    }

    /// Read `need` bytes starting at `off` within metadata block `blk` of table `tbl`.
    fn meta_at(&mut self, tbl: u64, blk: u64, off: usize, need: usize, out: &mut [u8]) -> Option<usize> {
        let mut mb = [0u8; META_BS];
        let (n0, mut nxt) = self.meta_block(tbl + blk, &mut mb)?;
        if off >= n0 { return None; }
        let take = core::cmp::min(n0 - off, need);
        out[..take].copy_from_slice(&mb[off..off + take]);
        let mut copied = take;
        while copied < need && n0 == META_BS {
            let mut mb2 = [0u8; META_BS];
            let (nn, np) = self.meta_block(nxt, &mut mb2)?;
            let t = core::cmp::min(nn, need - copied);
            out[copied..copied + t].copy_from_slice(&mb2[..t]);
            copied += t;
            nxt = np;
            if nn < META_BS { break; }
        }
        Some(copied)
    }

    /// Read an inode: up to 32 bytes for non-file types, 56-byte header +
    /// block size table (4 bytes per block) for files.
    fn inode(&mut self, iref: u64, buf: &mut [u8]) -> Option<usize> {
        let blk = iref >> 16;
        let off = (iref & 0xFFFF) as usize;
        let mut hdr = [0u8; 32];
        if self.meta_at(self.sb.inode_tbl, blk, off, 32, &mut hdr)? < 32 { return None; }
        let itype = rd16(&hdr, 0);
        let (hdr_len, mut file_size, mut frag_idx) = match itype {
            2 => (32usize, rd32(&hdr, 28) as usize, rd32(&hdr, 20)),
            9 => {
                let mut h = [0u8; 56];
                if self.meta_at(self.sb.inode_tbl, blk, off, 56, &mut h)? < 56 { return None; }
                (56usize, rd64(&h, 16) as usize, rd32(&h, 40))
            }
            _ => {
                // directories (1 basic 32 B / 8 extended 48 B), symlinks
                // (3/10, 24 B header + inline target), devices, ipc, etc.
                let mut h = [0u8; 48];
                if self.meta_at(self.sb.inode_tbl, blk, off, 48, &mut h)? < 32 { return None; }
                let take = core::cmp::min(buf.len(), 48);
                if buf.len() < take { return None; }
                buf[..take].copy_from_slice(&h[..take]);
                return Some(take);
            }
        };
        let bs = self.sb.block_size as usize;
        let nblk = if frag_idx == 0xFFFF_FFFF { (file_size + bs - 1) / bs } else { file_size / bs };
        let need = core::cmp::min(hdr_len + nblk * 4, buf.len());
        if buf.len() < hdr_len { return None; }
        let got = self.meta_at(self.sb.inode_tbl, blk, off, need, buf)?;
        let _ = (&mut file_size, &mut frag_idx);
        Some(got)
    }

    fn file_size_of(&self, inode: &[u8]) -> u64 {
        match rd16(inode, 0) {
            2 => rd32(inode, 28) as u64,
            9 => rd64(inode, 16),
            _ => 0,
        }
    }
    fn kind_of(itype: u16) -> u8 {
        match itype {
            1 | 8 => KIND_DIR,
            3 | 10 => KIND_SYMLINK,
            _ => KIND_FILE,
        }
    }
    fn file_layout(inode: &[u8]) -> Option<(u64, usize, usize)> {
        match rd16(inode, 0) {
            2 => Some((rd32(inode, 16) as u64, rd32(inode, 28) as usize, 32)),
            9 => Some((rd64(inode, 8), rd64(inode, 16) as usize, 56)),
            _ => None,
        }
    }

    /// Read [off, off+dst.len()) of a regular file (types 2/9).
    fn read_range(&mut self, inode: &[u8], off: usize, dst: &mut [u8]) -> Option<usize> {
        let itype = rd16(inode, 0);
        if itype != 2 && itype != 9 { return None; }
        let bs = self.sb.block_size as usize;
        let ext = itype == 9;
        let (blocks_start, file_size, sizes_at) = SqfsFs::<I>::file_layout(inode)?;
        let frag_idx = if ext { rd32(inode, 40) } else { rd32(inode, 20) };
        let block_off = rd32(inode, 24) as usize;
        let nblk = if frag_idx == 0xFFFF_FFFF { (file_size + bs - 1) / bs } else { file_size / bs };
        if off >= file_size || dst.is_empty() { return Some(0); }
        let want = core::cmp::min(dst.len(), file_size - off);
        let first_blk = off / bs;
        let mut loc = blocks_start;
        for i in 0..first_blk { loc += (rd32(inode, sizes_at + i * 4) & 0xFFFFFF) as u64; }
        let mut guard = Guard::acquire();
        let sc = guard.get();
        let mut produced = 0usize;
        let mut blk_pos = first_blk * bs;
        let mut i = first_blk;
        while produced < want && i < nblk {
            let bsz = rd32(inode, sizes_at + i * 4);
            let sz = (bsz & 0xFFFFFF) as usize;
            let unc = bsz & (1 << 24) != 0;
            let blk_len = core::cmp::min(bs, file_size - blk_pos);
            let have;
            if sz == 0 {
                for k in 0..blk_len { sc.cbuf[k] = 0; }
                have = blk_len;
            } else {
                if sz > sc.cbuf.len() { return None; }
                self.img.read_at(loc, &mut sc.cbuf[..sz]).ok()?;
                if unc {
                    have = core::cmp::min(sz, blk_len);
                } else {
                    let dn = inflate(&sc.cbuf[..sz], &mut sc.fbuf)?;
                    let n = core::cmp::min(dn, blk_len);
                    sc.cbuf[..n].copy_from_slice(&sc.fbuf[..n]);
                    have = n;
                }
            }
            let cur_off = off + produced;
            if cur_off >= blk_pos && cur_off < blk_pos + have {
                let src_start = cur_off - blk_pos;
                let n = core::cmp::min(have - src_start, want - produced);
                dst[produced..produced + n].copy_from_slice(&sc.cbuf[src_start..src_start + n]);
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
                self.img.read_at(self.sb.frag_tbl + (idx / 512 * 8) as u64, &mut lp).ok()?;
                let meta_loc = rd64(&lp, 0);
                let mut fblk = [0u8; META_BS];
                self.meta_block(meta_loc, &mut fblk)?;
                let eoff = (idx % 512) * 16;
                let fstart = rd64(&fblk, eoff);
                let fsize = rd32(&fblk, eoff + 8);
                let fsz2 = (fsize & 0xFFFFFF) as usize;
                let func = fsize & (1 << 24) != 0;
                if fsz2 > sc.cbuf.len() { return None; }
                self.img.read_at(fstart, &mut sc.cbuf[..fsz2]).ok()?;
                let s0 = cur_off - tail_start;
                let n = core::cmp::min(tail - s0, want - produced);
                if func {
                    for k in 0..n {
                        let pos = block_off + s0 + k;
                        dst[produced + k] = if pos < fsz2 { sc.cbuf[pos] } else { 0 };
                    }
                } else {
                    let dn = inflate(&sc.cbuf[..fsz2], &mut sc.fbuf)?;
                    for k in 0..n {
                        let pos = block_off + s0 + k;
                        dst[produced + k] = if pos < dn { sc.fbuf[pos] } else { 0 };
                    }
                }
                produced += n;
            }
        }
        Some(produced)
    }

    /// Resolve a canonical path to an inode_iref; returns `(iref, itype)`.
    /// Follows symlinks (including the final component) when `follow` is true.
    fn lookup(&mut self, canon: &[u8], follow: bool) -> Result<(u64, u16), u32> {
        #[allow(unused_assignments)]
        let mut cur_ref = self.sb.root_inode;
        #[allow(unused_assignments)]
        let mut cur_type = 1u16;
        let mut ibuf = [0u8; NAME_MAX];
        let mut depth = 0u32;
        // canonicalize (. and .. resolved, no trailing slash except "/")
        let (norm, len) = easy_svc::fs::norm_path(canon).ok_or(errno::ENAMETOOLONG)?;
        if len > NAME_MAX { return Err(errno::ENAMETOOLONG); }
        let mut path = [0u8; NAME_MAX];
        path[..len].copy_from_slice(&norm[..len]);
        let mut plen = len;
        'restart: loop {
            let mut i = 0usize;
            let mut cur_ref_l = self.sb.root_inode;
            let mut cur_type_l = 1u16;
            while i < plen {
                while i < plen && path[i] == b'/' { i += 1; }
                if i >= plen { break; }
                let st = i;
                while i < plen && path[i] != b'/' { i += 1; }
                let name = &path[st..i];
                if cur_type_l != 1 && cur_type_l != 8 { return Err(errno::ENOTDIR); }
                match self.dir_lookup(cur_ref_l, name)? {
                    Some((r, t)) => {
                        let is_last = path[i..plen].iter().all(|&c| c == b'/');
                        if (t == 3 || t == 10) && (!is_last || follow) {
                            depth += 1;
                            if depth > 40 { return Err(errno::ELOOP); }
                            let target_len = self.readlink_into(r, &mut ibuf)?;
                            let target = &ibuf[..target_len];
                            let mut np = [0u8; NAME_MAX];
                            let mut nlen;
                            if target.first() == Some(&b'/') {
                                if target.len() > NAME_MAX { return Err(errno::ENAMETOOLONG); }
                                np[..target.len()].copy_from_slice(target);
                                nlen = target.len();
                            } else {
                                // relative to the parent of this entry
                                let mut pn = st;
                                if pn > 1 { pn -= 1; } // drop slash before name
                                if pn > NAME_MAX { return Err(errno::ENAMETOOLONG); }
                                np[..pn].copy_from_slice(&path[..pn]);
                                nlen = pn;
                                if nlen + target.len() > NAME_MAX { return Err(errno::ENAMETOOLONG); }
                                np[nlen..nlen + target.len()].copy_from_slice(target);
                                nlen += target.len();
                            }
                            let tail = &path[i..plen];
                            if nlen + tail.len() > NAME_MAX { return Err(errno::ENAMETOOLONG); }
                            np[nlen..nlen + tail.len()].copy_from_slice(tail);
                            nlen += tail.len();
                            path = np;
                            plen = nlen;
                            continue 'restart;
                        }
                        cur_ref_l = r;
                        cur_type_l = t;
                    }
                    None => return Err(errno::ENOENT),
                }
            }
            cur_ref = cur_ref_l;
            cur_type = cur_type_l;
            break;
        }
        Ok((cur_ref, cur_type))
    }

    /// One directory lookup: returns the target `(iref, itype)`.
    fn dir_lookup(&mut self, dir_ref: u64, name: &[u8]) -> Result<Option<(u64, u16)>, u32> {
        let mut ibuf = [0u8; 40];
        if self.inode(dir_ref, &mut ibuf).is_none() { return Err(errno::EIO); }
        let itype = rd16(&ibuf, 0);
        if itype != 1 && itype != 8 { return Err(errno::ENOTDIR); }
        let (block_idx, file_size, block_off) = if itype == 8 {
            (rd32(&ibuf, 24) as u64, rd32(&ibuf, 20) as usize, rd16(&ibuf, 34) as usize)
        } else {
            (rd32(&ibuf, 16) as u64, rd16(&ibuf, 24) as usize, rd16(&ibuf, 26) as usize)
        };
        if file_size < 4 { return Ok(None); }
        let total = file_size - 3;
        let mut dbuf = [0u8; META_BS];
        let got = match self.meta_at(self.sb.dir_tbl, block_idx, block_off, total, &mut dbuf[..]) {
            Some(n) => n,
            None => return Err(errno::EIO),
        };
        let mut p = 0usize;
        let mut matched = None;
        while p + 12 <= got {
            let count = rd32(&dbuf, p) as usize;
            let start = rd32(&dbuf, p + 4) as u64;
            p += 12;
            for _ in 0..(count + 1) {
                if p + 8 > got { break; }
                let offset = rd16(&dbuf, p) as u64;
                let _inode_delta = rd16(&dbuf, p + 2);
                let etype = rd16(&dbuf, p + 4);
                // name_size is len-1; the name bytes follow without a NUL
                let name_sz = rd16(&dbuf, p + 6) as usize + 1;
                p += 8;
                if p + name_sz > got { break; }
                let nm = &dbuf[p..p + name_sz];
                p += name_sz;
                if nm == name { matched = Some(((start << 16) | offset, etype)); }
            }
        }
        Ok(matched)
    }

    fn readlink_into(&mut self, iref: u64, out: &mut [u8]) -> Result<usize, u32> {
        let mut ibuf = [0u8; 64];
        if self.inode(iref, &mut ibuf).is_none() { return Err(errno::EIO); }
        let itype = rd16(&ibuf, 0);
        if itype != 3 && itype != 10 { return Err(errno::EINVAL); }
        // Both types use squashfs_symlink_inode: symlink_size @16; the target
        // bytes follow inline at inode offset +24 (xattr id may follow type 10,
        // but the target itself is always inline in the metadata stream).
        let size = rd32(&ibuf, 20) as usize;
        if size > NAME_MAX { return Err(errno::ENAMETOOLONG); }
        let n = core::cmp::min(out.len(), size);
        let blk = iref >> 16;
        let ioff = (iref & 0xFFFF) as usize + 24;
        let mut tmp = [0u8; NAME_MAX];
        self.meta_at(self.sb.inode_tbl, blk, ioff, n, &mut tmp[..n]).ok_or(errno::EIO)?;
        out[..n].copy_from_slice(&tmp[..n]);
        Ok(n)
    }

    fn readdir_into(&mut self, dir_ref: u64, out: &mut [u8]) -> Result<usize, u32> {
        let mut ibuf = [0u8; 40];
        if self.inode(dir_ref, &mut ibuf).is_none() { return Err(errno::EIO); }
        let itype = rd16(&ibuf, 0);
        if itype != 1 && itype != 8 { return Err(errno::ENOTDIR); }
        let (block_idx, file_size, block_off) = if itype == 8 {
            (rd32(&ibuf, 24) as u64, rd32(&ibuf, 20) as usize, rd16(&ibuf, 34) as usize)
        } else {
            (rd32(&ibuf, 16) as u64, rd16(&ibuf, 24) as usize, rd16(&ibuf, 26) as usize)
        };
        if file_size < 4 { return Ok(0); }
        let total = file_size - 3;
        let mut dbuf = [0u8; META_BS];
        let got = self.meta_at(self.sb.dir_tbl, block_idx, block_off, total, &mut dbuf[..])
            .ok_or(errno::EIO)?;
        let mut p = 0usize;
        let mut w = 0usize;
        while p + 12 <= got {
            let count = rd32(&dbuf, p) as usize;
            p += 12;
            for _ in 0..(count + 1) {
                if p + 8 > got { break; }
                let _off = rd16(&dbuf, p);
                let _delta = rd16(&dbuf, p + 2);
                let etype = rd16(&dbuf, p + 4);
                let name_sz = rd16(&dbuf, p + 6) as usize + 1;
                p += 8;
                if p + name_sz > got { break; }
                let nm = &dbuf[p..p + name_sz];
                p += name_sz;
                if nm.is_empty() || nm == b"." || nm == b".." || nm.len() > 255 { continue; }
                if w + 2 + nm.len() > out.len() { return Ok(w); }
                out[w] = SqfsFs::<I>::kind_of(etype);
                out[w + 1] = nm.len() as u8;
                out[w + 2..w + 2 + nm.len()].copy_from_slice(nm);
                w += 2 + nm.len();
            }
        }
        Ok(w)
    }
}

impl<I: Image> Lower for SqfsFs<I> {
    fn stat(&mut self, path: &[u8]) -> Result<(u8, u64), u32> {
        let (r, t) = self.lookup(path, true)?;
        if t == 1 || t == 8 {
            let mut ib = [0u8; 40];
            if self.inode(r, &mut ib).is_none() { return Err(errno::EIO); }
            let sz = if rd16(&ib, 0) == 8 { rd32(&ib, 20) as u64 } else { rd16(&ib, 24) as u64 };
            return Ok((KIND_DIR, sz));
        }
        let mut ib = [0u8; NAME_MAX];
        if self.inode(r, &mut ib).is_none() { return Err(errno::EIO); }
        let ty = rd16(&ib, 0);
        Ok((SqfsFs::<I>::kind_of(ty), self.file_size_of(&ib)))
    }

    fn read_at(&mut self, path: &[u8], off: usize, out: &mut [u8]) -> Result<usize, u32> {
        let (r, t) = self.lookup(path, true)?;
        if t == 1 || t == 8 { return Err(errno::EISDIR); }
        let mut ib = [0u8; NAME_MAX];
        if self.inode(r, &mut ib).is_none() { return Err(errno::EIO); }
        self.read_range(&ib, off, out).ok_or(errno::EIO)
    }

    fn readlink(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let (r, t) = self.lookup(path, false)?;
        let _ = t;
        self.readlink_into(r, out)
    }

    fn readdir(&mut self, path: &[u8], out: &mut [u8]) -> Result<usize, u32> {
        let (r, t) = self.lookup(path, true)?;
        if t != 1 && t != 8 { return Err(errno::ENOTDIR); }
        self.readdir_into(r, out)
    }
}

const _: usize = NAME_MAX;
const _: u8 = KIND_FILE;

#[cfg(test)]
mod tests_host;
